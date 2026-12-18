//! Model factories: definitions, states, overrides, sequences, parents, children, recycling,
//! `after_creating`, bulk inserts and fake data.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(
    feature = "postgres",
    feature = "mysql",
    feature = "_sqlite",
    feature = "factory",
    feature = "jiff"
))]

use std::cell::Cell;
use std::rc::Rc;

use samavaya::db::{self, values};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::jiff::Timestamp;
use samavaya::model::{
    BelongsTo, BelongsToMany, CreateBuilder, Faker, HasMany, HasOne, Morph, MorphMany, MorphTo, create, factory,
    joined, model,
};
use samavaya::{Error, Result};

#[derive(Morph)]
pub enum Commentable {
    Post(Post),
    Video(Video),
}

#[model(table = "fa_users")]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub admin: bool,

    pub posts: HasMany<Post>,
    pub profile: HasOne<Option<Profile>>,
    pub roles: BelongsToMany<Role, RoleUser>,
}

#[factory(User)]
pub struct UserFactory;

impl UserFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<User> {
        create!(User {
            name: fake.name(),
            email: fake.unique().email(),
            admin: false,
        })
    }

    pub fn admin(self) -> Self {
        self.state(|user, _| user.set(User::admin, true))
    }
}

#[model(table = "fa_profiles")]
pub struct Profile {
    pub id: i64,
    pub user_id: i64,
    pub bio: String,

    pub user: BelongsTo<User>,
}

#[factory(Profile)]
pub struct ProfileFactory;

impl ProfileFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Profile> {
        create!(Profile {
            user: User::factory(),
            bio: fake.sentence(),
        })
    }
}

#[model(table = "fa_posts")]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub published: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    pub user: BelongsTo<User>,
    #[samavaya(table = "fa_post_tag")]
    pub tags: BelongsToMany<Tag, PostTag>,
    #[samavaya(morph = Comment::commentable)]
    pub comments: MorphMany<Comment>,
}

#[factory(Post)]
pub struct PostFactory;

impl PostFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Post> {
        create!(Post {
            user: User::factory(),
            title: fake.sentence(),
            published: false,
        })
    }

    pub fn published(self) -> Self {
        self.state(|post, _| post.set(Post::published, true))
    }

    pub fn titled(self, title: &str) -> Self {
        let title = title.to_owned();
        self.state(move |post, _| post.set(Post::title, &title))
    }
}

#[model(table = "fa_videos")]
pub struct Video {
    pub id: i64,
    pub user_id: i64,
    pub title: String,

    pub user: BelongsTo<User>,
}

#[factory(Video)]
pub struct VideoFactory;

impl VideoFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Video> {
        create!(Video {
            user: User::factory(),
            title: fake.sentence(),
        })
    }
}

#[model(table = "fa_comments")]
pub struct Comment {
    pub id: i64,
    pub user_id: i64,
    pub body: String,
    pub commentable_type: samavaya::model::MorphType<Commentable>,
    pub commentable_id: i64,

    pub user: BelongsTo<User>,
    pub commentable: MorphTo<Commentable>,
}

#[factory(Comment)]
pub struct CommentFactory;

impl CommentFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Comment> {
        create!(Comment {
            user: User::factory(),
            commentable: Post::factory(),
            body: fake.paragraph(),
        })
    }
}

#[model(table = "fa_tags")]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

#[factory(Tag)]
pub struct TagFactory;

impl TagFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Tag> {
        create!(Tag {
            name: fake.unique().word()
        })
    }
}

#[model(table = "fa_roles")]
pub struct Role {
    pub id: i64,
    pub name: String,
}

#[factory(Role)]
pub struct RoleFactory;

impl RoleFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<Role> {
        create!(Role {
            name: fake.unique().word()
        })
    }
}

/// The join row of posts and tags.
#[derive(samavaya::Table, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[samavaya(table = "fa_post_tag")]
pub struct PostTag {
    pub post_id: i64,
    pub tag_id: i64,
    #[samavaya(db_default)]
    pub pinned: bool,
}

/// The join row of users and roles.
#[derive(samavaya::Table, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[samavaya(table = "fa_role_user")]
pub struct RoleUser {
    pub user_id: i64,
    pub role_id: i64,
    pub level: String,
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-factories-{}.db", std::process::id()));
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

const TABLES: [&str; 9] = [
    "fa_users",
    "fa_profiles",
    "fa_posts",
    "fa_videos",
    "fa_comments",
    "fa_tags",
    "fa_post_tag",
    "fa_roles",
    "fa_role_user",
];

async fn execute(sql: String) -> Result<()> {
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

fn drop_tables() -> String {
    TABLES.map(|table| format!("DROP TABLE IF EXISTS {table}")).join("; ")
}

async fn create_tables() -> Result<()> {
    let (id, time, text) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)", "TEXT"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    execute(format!(
        "{}; \
         CREATE TABLE fa_users (id {id}, name {text} NOT NULL, email VARCHAR(255) NOT NULL UNIQUE, \
         admin BOOLEAN NOT NULL); \
         CREATE TABLE fa_profiles (id {id}, user_id BIGINT NOT NULL, bio {text} NOT NULL); \
         CREATE TABLE fa_posts (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL, published BOOLEAN NOT NULL, \
         created_at {time} NOT NULL, updated_at {time} NOT NULL); \
         CREATE TABLE fa_videos (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL); \
         CREATE TABLE fa_comments (id {id}, user_id BIGINT NOT NULL, body {text} NOT NULL, \
         commentable_type VARCHAR(20) NOT NULL, commentable_id BIGINT NOT NULL); \
         CREATE TABLE fa_tags (id {id}, name VARCHAR(255) NOT NULL UNIQUE); \
         CREATE TABLE fa_post_tag (post_id BIGINT NOT NULL, tag_id BIGINT NOT NULL, \
         pinned BOOLEAN NOT NULL DEFAULT FALSE); \
         CREATE TABLE fa_roles (id {id}, name VARCHAR(255) NOT NULL UNIQUE); \
         CREATE TABLE fa_role_user (user_id BIGINT NOT NULL, role_id BIGINT NOT NULL, level VARCHAR(20) NOT NULL)",
        drop_tables()
    ))
    .await
}

async fn count(table: &str) -> Result<i64> {
    db::table(table).count().await.map(|count| count as i64)
}

#[test]
fn factories_create_models_and_their_relations() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("factories-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                Faker::seed(42);
                definitions_states_and_overrides().await?;
                sequences().await?;
                parents().await?;
                children().await?;
                many_to_many().await?;
                recycling().await?;
                callbacks().await?;
                bulk_inserts().await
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

async fn definitions_states_and_overrides() -> Result<()> {
    let user = User::factory().create().await?;
    assert!(!user.name.is_empty());
    assert!(user.email.contains("@example."), "{}", user.email);
    assert!(!user.admin);

    // A state, and overrides after it, through a setter or `create!`.
    let admin = User::factory().admin().create().set(User::name, "Abigail").await?;
    assert!(admin.admin);
    assert_eq!(admin.name, "Abigail");
    let taylor = create!(User::factory() { name: "Taylor", email: "taylor@example.com" }).await?;
    assert_eq!(
        (taylor.name.as_str(), taylor.email.as_str()),
        ("Taylor", "taylor@example.com")
    );

    // A list of overridden creates, and an inline state.
    let pair = create!([User::factory() { name: "One" }, User::factory() { name: "Two" }]).await?;
    assert_eq!(
        pair.iter().map(|user| user.name.as_str()).collect::<Vec<_>>(),
        ["One", "Two"]
    );
    let inline = User::factory()
        .state(|user, _| user.set(User::name, "Inline"))
        .create()
        .await?;
    assert_eq!(inline.name, "Inline");

    // `count` creates several, each with its own fake values.
    let users = User::factory().admin().count(3).create().await?;
    assert_eq!(users.len(), 3);
    assert!(users.iter().all(|user| user.admin));
    assert_ne!(users[0].email, users[1].email);
    Ok(())
}

async fn sequences() -> Result<()> {
    let users = User::factory()
        .count(4)
        .sequence(|user, _, index| user.set(User::admin, index % 2 == 0))
        .create()
        .await?;
    assert_eq!(
        users.iter().map(|user| user.admin).collect::<Vec<_>>(),
        [true, false, true, false]
    );
    Ok(())
}

async fn parents() -> Result<()> {
    // The definition's parent is created with the model, and loaded on it.
    let users_before = count("fa_users").await?;
    let post = Post::factory().create().await?;
    assert_eq!(post.user.id, post.user_id);
    assert_eq!(count("fa_users").await?, users_before + 1);

    // A parent given replaces the definition's, which isn't created.
    let author = User::factory().create().await?;
    let users_before = count("fa_users").await?;
    let posts = Post::factory().count(3).for_(Post::user, &author).create().await?;
    assert!(
        posts
            .iter()
            .all(|post| post.user_id == author.id && post.user.id == author.id)
    );
    let overridden = create!(Post::factory() { user: &author }).await?;
    assert_eq!(overridden.user_id, author.id);
    let by_key = create!(Post::factory() { user_id: author.id }).await?;
    assert_eq!(by_key.user_id, author.id);
    assert_eq!(count("fa_users").await?, users_before);

    // A factory given to `for_` creates one parent for every model.
    let posts = Post::factory()
        .count(3)
        .for_(Post::user, User::factory().admin())
        .create()
        .await?;
    assert_eq!(count("fa_users").await?, users_before + 1);
    assert!(
        posts
            .iter()
            .all(|post| post.user_id == posts[0].user_id && post.user.admin)
    );

    // A `morph_to` parent: the definition's post, a given video, or one video for all.
    let comment = Comment::factory().create().await?;
    assert!(matches!(&*comment.commentable, Commentable::Post(post) if post.id == comment.commentable_id));
    let video = Video::factory().create().await?;
    let comments = Comment::factory()
        .count(2)
        .for_(Comment::commentable, &video)
        .create()
        .await?;
    assert!(comments.iter().all(|comment| comment.commentable_id == video.id));
    let videos_before = count("fa_videos").await?;
    Comment::factory()
        .count(2)
        .for_(Comment::commentable, Video::factory())
        .create()
        .await?;
    assert_eq!(count("fa_videos").await?, videos_before + 1);

    // A factory can't set a relation in an update.
    let mut post = post;
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = samavaya::model::update!(post { user: User::factory() });
    }));
    assert!(panic.is_err());
    Ok(())
}

async fn children() -> Result<()> {
    let users_before = count("fa_users").await?;
    let user = User::factory()
        .has(User::posts, Post::factory().published().count(3))
        .create()
        .await?;
    assert_eq!(user.posts.len(), 3);
    assert!(
        user.posts
            .iter()
            .all(|post| post.published && post.user_id == user.id && post.user.id == user.id)
    );
    // The posts' own default users aren't created.
    assert_eq!(count("fa_users").await?, users_before + 1);

    // A `has_one` takes one factory, and nested `has` builds trees.
    let user = User::factory().has(User::profile, Profile::factory()).create().await?;
    assert_eq!(user.profile.as_ref().map(|profile| profile.user_id), Some(user.id));
    let users = User::factory()
        .count(2)
        .has(
            User::posts,
            Post::factory()
                .count(2)
                .has(Post::comments, Comment::factory().count(2)),
        )
        .create()
        .await?;
    assert!(users.iter().all(|user| user.posts.len() == 2));
    assert!(
        users
            .iter()
            .flat_map(|user| user.posts.iter())
            .all(|post| post.comments.len() == 2)
    );
    let error = User::factory()
        .has(User::profile, Profile::factory().count(2))
        .create()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidQuery(_)), "{error}");

    // `has` after `create!`'s overrides.
    let user = create!(User::factory() { name: "Parent" })
        .has(User::posts, Post::factory().titled("Child"))
        .await?;
    assert_eq!(
        user.posts.iter().map(|post| post.title.as_str()).collect::<Vec<_>>(),
        ["Child"]
    );
    Ok(())
}

async fn many_to_many() -> Result<()> {
    // Created and attached, with join columns.
    let post = Post::factory()
        .has(Post::tags, Tag::factory().count(2))
        .create()
        .await?;
    assert_eq!(post.tags.len(), 2);
    assert!(post.tags.iter().all(|tag| !tag.join.pinned));
    let post = Post::factory()
        .has(Post::tags, (Tag::factory().count(2), values! { pinned: true }))
        .create()
        .await?;
    assert!(post.tags.iter().all(|tag| tag.join.pinned));

    // Existing models attached to each model, with join columns by index.
    let tags = Tag::factory().count(2).create().await?;
    let posts = Post::factory()
        .count(2)
        .has(Post::tags, (&tags, |index: usize| values! { pinned: index == 0 }))
        .create()
        .await?;
    for post in &posts {
        let mut pinned: Vec<(i64, bool)> = post.tags.iter().map(|tag| (tag.id, tag.join.pinned)).collect();
        pinned.sort();
        assert_eq!(pinned, [(tags[0].id, true), (tags[1].id, false)]);
    }

    // A typed join row's columns, from `joined!`.
    let user = User::factory()
        .has(User::roles, (Role::factory(), joined!(RoleUser { level: "owner" })))
        .create()
        .await?;
    assert_eq!(
        user.roles
            .iter()
            .map(|role| role.join.level.as_str())
            .collect::<Vec<_>>(),
        ["owner"]
    );
    Ok(())
}

async fn recycling() -> Result<()> {
    // One user for the comments and for the posts they're on.
    let user = User::factory().create().await?;
    let users_before = count("fa_users").await?;
    let comments = Comment::factory().count(3).recycle(&user).create().await?;
    assert_eq!(count("fa_users").await?, users_before);
    assert!(comments.iter().all(|comment| comment.user_id == user.id));
    let post_ids: Vec<i64> = comments.iter().map(|comment| comment.commentable_id).collect();
    let posts = Post::query().filter(Post::id.is_in(post_ids)).get().await?;
    assert!(posts.iter().all(|post| post.user_id == user.id));

    // A list is picked from; `recycle` on a `create!` override reaches its parents.
    let users = User::factory().count(2).create().await?;
    let ids: Vec<i64> = users.iter().map(|user| user.id).collect();
    let posts = Post::factory().count(6).recycle(&users).create().await?;
    assert!(posts.iter().all(|post| ids.contains(&post.user_id)));
    let comment = create!(Comment::factory() { body: "Thanks!" }).recycle(&user).await?;
    assert_eq!(comment.user_id, user.id);
    assert_eq!(count("fa_users").await?, users_before + 2);
    Ok(())
}

async fn callbacks() -> Result<()> {
    let seen = Rc::new(Cell::new(0));
    let counter = seen.clone();
    let users = User::factory()
        .has(User::posts, Post::factory())
        .after_creating(move |user: User| {
            let counter = counter.clone();
            async move {
                // Related models are created first.
                assert_eq!(user.posts.len(), 1);
                counter.set(counter.get() + 1);
                Ok(())
            }
        })
        .count(2)
        .create()
        .await?;
    assert_eq!((users.len(), seen.get()), (2, 2));

    // An error rolls the create back.
    let users_before = count("fa_users").await?;
    let error = User::factory()
        .after_creating(|_| async { Err(Error::InvalidQuery("stop")) })
        .create()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidQuery("stop")));
    assert_eq!(count("fa_users").await?, users_before);
    Ok(())
}

async fn bulk_inserts() -> Result<()> {
    let users = User::factory().count(2).create().await?;
    let posts_before = count("fa_posts").await?;
    let inserted = Post::factory().count(250).recycle(&users).insert().await?;
    assert_eq!(inserted, 250);
    assert_eq!(count("fa_posts").await?, posts_before + 250);
    // Timestamps are set.
    let latest = Post::query().latest("id").first().await?.expect("a post");
    assert!(latest.created_at > Timestamp::UNIX_EPOCH);

    // A parent that would need creating fails before inserting anything.
    let error = Post::factory().count(2).insert().await.unwrap_err();
    assert!(matches!(error, Error::InvalidQuery(_)), "{error}");
    let error = User::factory()
        .has(User::posts, Post::factory())
        .count(2)
        .insert()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidQuery(_)), "{error}");
    assert_eq!(count("fa_posts").await?, posts_before + 250);
    Ok(())
}
