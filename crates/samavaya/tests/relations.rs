//! Relations: relation fields, eager loading, relation queries, conditions, aggregates and
//! join-table writes.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use std::panic::{AssertUnwindSafe, catch_unwind};

use karmaio::stream::Stream;
use samavaya::db::{self, values};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{BelongsTo, BelongsToMany, HasMany, HasOne, Load, Relation, create, model, update};
use samavaya::{Dialect, Error, Result};

#[model(table = "rl_users")]
pub struct User {
    pub id: i64,
    pub name: String,
    pub manager_id: Option<i64>,

    pub posts: HasMany<Post>,
    pub profile: HasOne<Option<Profile>>,
    #[samavaya(filter = Post::published.eq(true))]
    pub published_posts: HasMany<Post>,
    #[samavaya(latest_of_many)]
    pub latest_post: HasOne<Option<Post>>,
    #[samavaya(of_many(Post::votes, max))]
    pub top_post: HasOne<Option<Post>>,
    pub manager: BelongsTo<Option<User>>,
    #[samavaya(foreign_key = "manager_id")]
    pub reports: HasMany<User>,
    pub roles: BelongsToMany<Role, RoleUser>,
    #[samavaya(filter = RoleUser::level.eq("admin"))]
    pub admin_roles: BelongsToMany<Role, RoleUser>,
}

#[model(table = "rl_profiles")]
pub struct Profile {
    pub id: i64,
    pub user_id: i64,
    pub bio: String,

    pub user: BelongsTo<User>,
}

#[model(table = "rl_posts")]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub votes: i64,
    pub published: bool,

    pub user: BelongsTo<User>,
    pub comments: HasMany<Comment>,
    #[samavaya(table = "rl_post_tag")]
    pub tags: BelongsToMany<Tag>,
}

#[model(table = "rl_comments")]
pub struct Comment {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    #[samavaya(db_default)]
    pub approved: bool,

    pub post: BelongsTo<Post>,
}

#[model(table = "rl_tags")]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

#[model(table = "rl_roles")]
pub struct Role {
    pub id: i64,
    pub name: String,

    pub users: BelongsToMany<User, RoleUser>,
}

/// The join row of users and roles.
#[derive(samavaya::Table, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[samavaya(table = "rl_role_user")]
pub struct RoleUser {
    pub user_id: i64,
    pub role_id: i64,
    #[samavaya(db_default)]
    pub level: String,
}

#[test]
fn relation_conditions_compile_to_correlated_subqueries() {
    let sql = |query: db::Builder<User>| query.to_sql(Dialect::Postgres).unwrap();

    assert_eq!(
        sql(User::query().has(User::posts)),
        r#"SELECT "rl_users".* FROM "rl_users" WHERE EXISTS (SELECT "rl_posts".* FROM "rl_posts" WHERE "rl_posts"."user_id" = "rl_users"."id")"#
    );
    assert_eq!(
        sql(User::query().filter(User::posts.count_where(Post::votes.gt(5)).ge(2))),
        r#"SELECT "rl_users".* FROM "rl_users" WHERE (SELECT CAST(COUNT(*) AS BIGINT) FROM "rl_posts" WHERE "rl_posts"."votes" > $1 AND "rl_posts"."user_id" = "rl_users"."id") >= $2"#
    );
    // A relation to the model's own table reads it under an alias.
    assert_eq!(
        sql(User::query().has(User::reports)),
        r#"SELECT "rl_users".* FROM "rl_users" WHERE EXISTS (SELECT "rl_users_1".* FROM "rl_users" AS "rl_users_1" WHERE "rl_users_1"."manager_id" = "rl_users"."id")"#
    );
    assert_eq!(
        Post::query()
            .join_relation(Post::tags)
            .to_sql(Dialect::Postgres)
            .unwrap(),
        r#"SELECT "rl_posts".* FROM "rl_posts" INNER JOIN "rl_post_tag" ON "rl_post_tag"."post_id" = "rl_posts"."id" INNER JOIN "rl_tags" ON "rl_tags"."id" = "rl_post_tag"."tag_id""#
    );
}

#[test]
fn unloaded_relations_panic_with_the_call_that_loads_them() {
    let post = Post {
        id: 1,
        user_id: 1,
        title: "Unloaded".into(),
        votes: 0,
        published: false,
        user: BelongsTo::__unloaded("Post::user"),
        comments: HasMany::__unloaded("Post::comments"),
        tags: BelongsToMany::__unloaded("Post::tags"),
    };
    assert!(!post.comments.is_loaded());
    assert!(post.comments.try_loaded().is_none());
    let message = catch_unwind(AssertUnwindSafe(|| post.comments.len()))
        .unwrap_err()
        .downcast::<String>()
        .unwrap();
    assert_eq!(
        *message,
        "Post::comments isn't loaded; add `.with(Post::comments)` to the query, or call `load(Post::comments)`"
    );
    let message = catch_unwind(AssertUnwindSafe(|| post.comments.sum(Comment::id)))
        .unwrap_err()
        .downcast::<String>()
        .unwrap();
    assert!(
        message.contains("add `.with_sum(Post::comments, rl_comments::id)`"),
        "{message}"
    );
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-relations-{}.db", std::process::id()));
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

const TABLES: &str = "rl_users, rl_profiles, rl_posts, rl_comments, rl_tags, rl_post_tag, rl_roles, rl_role_user";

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
         CREATE TABLE rl_users (id {id}, name {text} NOT NULL, manager_id BIGINT); \
         CREATE TABLE rl_profiles (id {id}, user_id BIGINT NOT NULL, bio {text} NOT NULL); \
         CREATE TABLE rl_posts (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL, votes BIGINT NOT NULL, \
         published BOOLEAN NOT NULL); \
         CREATE TABLE rl_comments (id {id}, post_id BIGINT NOT NULL, body {text} NOT NULL, \
         approved BOOLEAN NOT NULL DEFAULT FALSE); \
         CREATE TABLE rl_tags (id {id}, name {text} NOT NULL); \
         CREATE TABLE rl_post_tag (post_id BIGINT NOT NULL, tag_id BIGINT NOT NULL); \
         CREATE TABLE rl_roles (id {id}, name {text} NOT NULL); \
         CREATE TABLE rl_role_user (user_id BIGINT NOT NULL, role_id BIGINT NOT NULL, \
         level VARCHAR(20) NOT NULL DEFAULT 'member')",
        drop_tables()
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn relations_load_filter_and_write() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("relations-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                seed().await?;
                eager_loading().await?;
                loading_later().await?;
                conditions().await?;
                aggregates().await?;
                relation_queries().await?;
                join_table_writes().await?;
                assigning_parents().await?;
                nested_creates().await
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

async fn nested_creates() -> Result<()> {
    // A struct literal in a `belongs_to` field creates the parent first; a list in a child
    // relation field creates the children after. The relations come back loaded.
    let post = create!(Post {
        title: "Nested",
        votes: 1,
        published: true,
        user: User { name: "Nora" },
        comments: [
            Comment { body: "First" },
            Comment {
                body: "Second",
                approved: true
            }
        ],
        tags: [Tag { name: "nested-a" }, Tag { name: "nested-b" }],
    })
    .await?;
    assert_eq!((post.user_id, post.user.name.as_str()), (post.user.id, "Nora"));
    assert_eq!(
        post.comments
            .iter()
            .map(|c| (c.post_id, c.body.as_str(), c.approved))
            .collect::<Vec<_>>(),
        [(post.id, "First", false), (post.id, "Second", true)]
    );
    assert_eq!(
        post.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["nested-a", "nested-b"]
    );
    assert_eq!(post.tags().count().await?, 2);
    // Each child holds its parent, without the parent's children.
    let parent = &post.comments[1].post;
    assert_eq!((parent.id, parent.user.name.as_str()), (post.id, "Nora"));
    assert!(!parent.comments.is_loaded());

    // Deeper, a `has_one` taking one model, and many-to-many children read back with their
    // join rows.
    let user = create!(User {
        name: "Nest",
        profile: Profile { bio: "Hi" },
        posts: [Post {
            title: "P1",
            votes: 0,
            published: false,
            comments: [Comment { body: "Deep" }],
        }],
        roles: [Role { name: "nested-role" }],
    })
    .await?;
    assert_eq!(user.profile.as_ref().map(|p| p.bio.as_str()), Some("Hi"));
    assert_eq!(
        (user.posts[0].user_id, user.posts[0].comments[0].body.as_str()),
        (user.id, "Deep")
    );
    assert_eq!(
        user.roles
            .iter()
            .map(|r| (r.name.as_str(), r.join.level.as_str()))
            .collect::<Vec<_>>(),
        [("nested-role", "member")]
    );
    let profile = user.profile.as_ref().expect("a profile");
    assert_eq!(profile.user.name, "Nest");
    assert_eq!(user.posts[0].user.id, user.id);
    assert_eq!(user.posts[0].comments[0].post.title, "P1");

    // A parent can be a create built elsewhere, which may nest creates itself.
    let guest = false;
    let author = if guest {
        create!(User { name: "Guest" })
    } else {
        create!(User {
            name: "Built",
            profile: Profile { bio: "Deep" }
        })
    };
    let built = create!(Post {
        title: "Built",
        votes: 0,
        published: false,
        user: author
    })
    .await?;
    assert_eq!((built.user_id, built.user.name.as_str()), (built.user.id, "Built"));
    assert_eq!(built.user.profile.as_ref().map(|p| p.bio.as_str()), Some("Deep"));
    // The builder form, for an optional parent; a later value replaces the create.
    let report = User::create()
        .set(User::name, "Report")
        .set(User::manager, create!(User { name: "Unused" }))
        .set(User::manager, create!(User { name: "Manager" }))
        .await?;
    assert_eq!(report.manager.as_ref().map(|m| m.name.as_str()), Some("Manager"));
    assert!(!User::query().filter(User::name.eq("Unused")).exists().await?);
    // A child that fails rolls the parent back.
    let failed = create!(Post {
        title: "Failed",
        votes: 0,
        published: false,
        user: create!(User { name: "Rolled back" }),
        comments: [Comment {}],
    });
    assert!(matches!(failed.await, Err(Error::MissingColumns { .. })));
    assert!(!User::query().filter(User::name.eq("Rolled back")).exists().await?);

    // Children can be a list of creates built at run time; it may be empty.
    let bodies = ["one", "two", "three"];
    let comments: Vec<_> = bodies.iter().map(|body| create!(Comment { body: *body, .. })).collect();
    let listed = create!(Post {
        title: "Listed",
        votes: 0,
        published: false,
        user: &user,
        comments,
        tags: vec![create!(Tag { name: "listed" })],
    })
    .await?;
    assert_eq!(
        listed.comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>(),
        bodies
    );
    assert!(
        listed
            .comments
            .iter()
            .all(|c| c.post_id == listed.id && c.post.id == listed.id)
    );
    assert_eq!(
        listed.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["listed"]
    );
    let none = create!(Post {
        title: "None",
        votes: 0,
        published: false,
        user: &user,
        comments: Vec::new(),
    })
    .await?;
    assert!(none.comments.is_loaded() && none.comments.is_empty());

    // The builder form adds to the children given before, and many-to-many ones are read back.
    let built = create!(User {
        name: "Children",
        posts: [Post {
            title: "C1",
            votes: 0,
            published: false
        }],
    })
    .children(
        User::posts,
        (2..4).map(|n| {
            create!(Post {
                title: format!("C{n}"),
                votes: n,
                published: false,
                ..
            })
        }),
    )
    .children(User::roles, [create!(Role { name: "first" })])
    .children(User::roles, [create!(Role { name: "second" })])
    .children(User::profile, [create!(Profile { bio: "Only", .. })])
    .await?;
    let titles: Vec<_> = built.posts.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["C1", "C2", "C3"]);
    assert!(
        built
            .posts
            .iter()
            .all(|p| p.user.id == built.id && !p.user.posts.is_loaded())
    );
    assert_eq!(
        built.roles.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(built.profile.as_ref().map(|p| p.bio.as_str()), Some("Only"));

    // An empty list creates nothing, and leaves room for a model given later.
    let later = create!(User { name: "Later" })
        .children(User::profile, None)
        .children(User::profile, [create!(Profile { bio: "Added", .. })])
        .children(User::profile, Vec::new())
        .await?;
    assert_eq!(later.profile.as_ref().map(|p| p.bio.as_str()), Some("Added"));
    let without = create!(User { name: "Without" }).children(User::profile, None).await?;
    assert!(without.profile.is_loaded() && without.profile.is_none());

    // A `has_one` takes one model, a failing child rolls everything back, and a `belongs_to`
    // isn't a child relation.
    let users = User::query().count().await?;
    let two_profiles =
        create!(User { name: "Two" }).children(User::profile, ["a", "b"].map(|bio| create!(Profile { bio, .. })));
    assert!(matches!(two_profiles.await, Err(Error::InvalidQuery(_))));
    let incomplete = create!(User { name: "Incomplete" }).children(User::posts, [create!(Post { .. })]);
    assert!(matches!(incomplete.await, Err(Error::MissingColumns { .. })));
    assert_eq!(User::query().count().await?, users);
    let twice = create!(User { name: "Twice" })
        .children(User::profile, [create!(Profile { bio: "a", .. })])
        .children(User::profile, [create!(Profile { bio: "b", .. })]);
    assert!(matches!(twice.await, Err(Error::InvalidQuery(_))));
    assert_eq!(User::query().count().await?, users);
    assert!(catch_unwind(|| Post::create().children(Post::user, [create!(User { name: "Parent" })])).is_err());
    // Nor does `set` take a child: it panics at once, before anything runs.
    assert!(catch_unwind(|| User::create().set(User::profile, create!(Profile { bio: "Child", .. }))).is_err());
    assert!(catch_unwind(|| User::create().set(User::posts, create!(Post { .. }))).is_err());
    assert!(catch_unwind(|| User::create().set(User::roles, create!(Role { name: "Child" }))).is_err());

    // Creates with related models can't become an update of a model found: nothing is written.
    let found = User::query().filter(User::name.eq("Nest"));
    let users = User::query().count().await?;
    let with_parent = found.update_or_create(create!(User {
        name: "Renamed",
        manager: User { name: "Boss" }
    }));
    assert!(matches!(with_parent.await, Err(Error::InvalidQuery(_))));
    let with_children = found.update_or_create(create!(User {
        name: "Renamed",
        roles: [Role { name: "unused" }]
    }));
    assert!(matches!(with_children.await, Err(Error::InvalidQuery(_))));
    assert_eq!(User::query().count().await?, users);
    assert!(found.exists().await?);

    // Nested creates through a relation.
    let created = create!(user.posts() {
        title: "P2",
        votes: 0,
        published: true,
        comments: [Comment { body: "Via relation" }],
    })
    .await?;
    assert_eq!((created.user_id, created.comments.len()), (user.id, 1));
    assert_eq!(created.comments[0].post.title, "P2");

    // A failure rolls back everything, the parents too.
    let users = User::query().count().await?;
    let taken = post.comments[0].id;
    let failed = create!(Post {
        title: "Bad",
        votes: 0,
        published: false,
        user: User { name: "Ghost" },
        comments: [Comment {
            id: taken,
            body: "Taken"
        }],
    })
    .await;
    assert!(failed.is_err());
    assert_eq!(User::query().count().await?, users);
    assert!(Post::first_where(Post::title.eq("Bad")).await?.is_none());
    Ok(())
}

async fn seed() -> Result<()> {
    let alice = create!(User { name: "Alice" }).await?;
    let bob = create!(User {
        name: "Bob",
        manager: Some(&alice)
    })
    .await?;
    // Assigning a parent loads it.
    assert_eq!(bob.manager_id, Some(alice.id));
    assert_eq!(bob.manager.as_ref().map(|m| m.name.as_str()), Some("Alice"));
    create!(User {
        name: "Carol",
        manager_id: alice.id
    })
    .await?;

    // Through a relation, the foreign key is set.
    let profile = create!(alice.profile() { bio: "Alice's bio" }).await?;
    assert_eq!(profile.user_id, alice.id);

    let a1 = create!(alice.posts() { title: "A1", votes: 3, published: true }).await?;
    create!(alice.posts() { title: "A2", votes: 10, published: false }).await?;
    let a3 = create!(alice.posts() { title: "A3", votes: 7, published: true }).await?;
    let b1 = create!(Post {
        title: "B1",
        votes: 5,
        published: true,
        user: &bob
    })
    .await?;
    assert_eq!((b1.user_id, b1.user.name.as_str()), (bob.id, "Bob"));

    create!(a1.comments() { body: "Nice", approved: true }).await?;
    create!(a1.comments() { body: "Spam" }).await?;
    create!(a3.comments() { body: "Thanks", approved: true }).await?;

    let rust = create!(Tag { name: "rust" }).await?;
    let sql = create!(Tag { name: "sql" }).await?;
    create!(Tag { name: "web" }).await?;
    a1.tags().attach([&rust, &sql]).await?;

    let admin = create!(Role { name: "admin" }).await?;
    let editor = create!(Role { name: "editor" }).await?;
    alice
        .roles()
        .attach([(&admin, values! { level: "admin" }), (&editor, values! {})])
        .await?;
    bob.roles().attach(editor.id).await?;
    Ok(())
}

fn names<'a>(models: impl IntoIterator<Item = &'a Post>) -> Vec<&'a str> {
    models.into_iter().map(|post| post.title.as_str()).collect()
}

async fn eager_loading() -> Result<()> {
    // One-to-one relations load through a join, to-many ones with a query each.
    let posts = Post::query()
        .with((Post::user, Post::comments))
        .order_by(Post::id)
        .get()
        .await?;
    assert_eq!(
        posts
            .iter()
            .map(|p| (p.user.name.as_str(), p.comments.len()))
            .collect::<Vec<_>>(),
        [("Alice", 2), ("Alice", 0), ("Alice", 1), ("Bob", 0)]
    );

    let users = User::query()
        .with((
            User::posts
                .query(|posts| posts.order_by(Post::id))
                .with(Post::comments.query(|comments| comments.filter(Comment::approved.eq(true)))),
            User::profile,
            User::latest_post,
            User::top_post,
            User::published_posts.query(|posts| posts.order_by(Post::id)),
            User::manager,
            User::reports.query(|users| users.order_by(User::id)),
            User::roles.query(|roles| roles.order_by(Role::id)),
        ))
        .with(User::admin_roles)
        .order_by(User::id)
        .get()
        .await?;
    let [alice, bob, carol] = &users[..] else {
        panic!("three users")
    };

    assert_eq!(names(&alice.posts), ["A1", "A2", "A3"]);
    assert_eq!(alice.posts[0].comments.len(), 1);
    assert_eq!(names(&bob.posts), ["B1"]);
    assert!(carol.posts.is_empty());

    assert_eq!(alice.profile.as_ref().map(|p| p.bio.as_str()), Some("Alice's bio"));
    assert!(bob.profile.is_none());

    // One of many: the latest by key, and the most votes.
    assert_eq!(alice.latest_post.as_ref().map(|p| p.title.as_str()), Some("A3"));
    assert_eq!(alice.top_post.as_ref().map(|p| p.title.as_str()), Some("A2"));
    assert_eq!(bob.top_post.as_ref().map(|p| p.title.as_str()), Some("B1"));
    assert!(carol.latest_post.is_none());

    assert_eq!(names(&alice.published_posts), ["A1", "A3"]);

    // Relations to the model's own table.
    assert!(alice.manager.is_none());
    assert_eq!(bob.manager.as_ref().map(|m| m.name.as_str()), Some("Alice"));
    assert_eq!(
        alice.reports.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["Bob", "Carol"]
    );

    // Join rows.
    assert_eq!(
        alice
            .roles
            .iter()
            .map(|role| (role.name.as_str(), role.join.level.as_str()))
            .collect::<Vec<_>>(),
        [("admin", "admin"), ("editor", "member")]
    );
    assert_eq!(alice.admin_roles.len(), 1);
    assert!(bob.admin_roles.is_empty());

    // A limit applies to each parent's models.
    let users = User::query()
        .with(User::posts.query(|posts| posts.order_by(Post::votes.desc()).limit(1)))
        .order_by(User::id)
        .get()
        .await?;
    assert_eq!(
        users.iter().map(|u| names(&u.posts)).collect::<Vec<_>>(),
        [vec!["A2"], vec!["B1"], vec![]]
    );
    let users = User::query()
        .with(User::posts.query(|posts| posts.order_by(Post::id).offset(1).limit(1)))
        .order_by(User::id)
        .get()
        .await?;
    assert_eq!(
        users.iter().map(|u| names(&u.posts)).collect::<Vec<_>>(),
        [vec!["A2"], vec![], vec![]]
    );

    // Pages of a chunked query load their relations too; a cursor can't.
    let mut pages = Post::query().with(Post::user).order_by(Post::id).chunk(3);
    let mut users = Vec::new();
    while let Some(page) = pages.next().await {
        users.extend(page?.into_iter().map(|post| post.user.name.clone()));
    }
    assert_eq!(users, ["Alice", "Alice", "Alice", "Bob"]);
    let mut cursor = Post::query().with(Post::user).cursor();
    assert!(matches!(cursor.next().await, Some(Err(Error::InvalidQuery(_)))));

    // A post's user is required: a missing one is an error.
    db::query!("UPDATE rl_posts SET user_id = 999 WHERE title = 'B1'")
        .execute()
        .await?;
    let missing = Post::query().with(Post::user).get().await;
    assert!(
        matches!(missing, Err(Error::ModelNotFound { model: "User", key: Some(ref key) }) if key == "999"),
        "{missing:?}"
    );
    let mut lonely = Post::query().filter(Post::title.eq("B1")).get().await?;
    let missing = lonely.load(Post::user).await;
    assert!(matches!(missing, Err(Error::ModelNotFound { .. })), "{missing:?}");
    db::query!("UPDATE rl_posts SET user_id = (SELECT id FROM rl_users WHERE name = 'Bob') WHERE title = 'B1'")
        .execute()
        .await?;
    Ok(())
}

async fn loading_later() -> Result<()> {
    let mut posts = Post::query().order_by(Post::id).get().await?;
    assert!(!posts[0].user.is_loaded());
    posts.load((Post::user, Post::tags)).await?;
    assert_eq!(posts[0].user.name, "Alice");
    let mut tags: Vec<&str> = posts[0].tags.iter().map(|t| t.name.as_str()).collect();
    tags.sort_unstable();
    assert_eq!(tags, ["rust", "sql"]);

    // `load_missing` loads only what is missing, and nested relations of models loaded before.
    let mut users = User::query().order_by(User::id).get().await?;
    users[0].load(User::posts).await?;
    users[0].posts[0].title = "changed in memory".into();
    users.load_missing(User::posts.with(Post::comments)).await?;
    assert_eq!(users[0].posts[0].title, "changed in memory");
    assert_eq!(users[0].posts[0].comments.len(), 2);
    assert_eq!(names(&users[1].posts), ["B1"]);

    // Loading into a loaded relation's models.
    users[1].posts.load(Post::comments).await?;
    assert!(users[1].posts[0].comments.is_empty());
    Ok(())
}

async fn conditions() -> Result<()> {
    let names = |users: Vec<User>| users.into_iter().map(|u| u.name).collect::<Vec<_>>();
    let query = || User::query().order_by(User::id);

    // `with_required` filters and loads alike, including the relation's own filter.
    let loaded = |users: Vec<User>| {
        users
            .into_iter()
            .map(|u| {
                let posts = if u.posts.is_loaded() {
                    &u.posts
                } else {
                    &u.published_posts
                };
                let mut titles: Vec<String> = posts.iter().map(|p| p.title.clone()).collect();
                titles.sort();
                (u.name, titles)
            })
            .collect::<Vec<_>>()
    };
    let required = query().with_required(User::published_posts).get().await?;
    assert_eq!(
        loaded(required),
        [
            ("Alice".to_owned(), vec!["A1".to_owned(), "A3".to_owned()]),
            ("Bob".to_owned(), vec!["B1".to_owned()])
        ]
    );
    let required = query()
        .with_required_where(User::posts, Post::votes.gt(6))
        .get()
        .await?;
    assert_eq!(
        loaded(required),
        [("Alice".to_owned(), vec!["A2".to_owned(), "A3".to_owned()])]
    );
    let required = query()
        .with_required(User::posts.query(|q| q.filter(Post::votes.lt(4))))
        .get()
        .await?;
    assert_eq!(loaded(required), [("Alice".to_owned(), vec!["A1".to_owned()])]);

    assert_eq!(names(query().has(User::posts).get().await?), ["Alice", "Bob"]);
    assert_eq!(names(query().doesnt_have(User::posts).get().await?), ["Carol"]);
    assert_eq!(
        names(query().has_where(User::posts, Post::votes.gt(8)).get().await?),
        ["Alice"]
    );
    assert_eq!(
        names(query().doesnt_have_where(User::posts, Post::votes.gt(8)).get().await?),
        ["Bob", "Carol"]
    );
    assert_eq!(
        names(
            query()
                .filter(User::posts.count().ge(2) | User::name.eq("Carol"))
                .get()
                .await?
        ),
        ["Alice", "Carol"]
    );
    assert_eq!(
        names(
            query()
                .filter(User::posts.count_where(Post::published.eq(true)).eq(1))
                .get()
                .await?
        ),
        ["Bob"]
    );
    // Nested: users with a post that has an approved comment.
    assert_eq!(
        names(
            query()
                .has_where(User::posts, Post::comments.exists_where(Comment::approved.eq(true)))
                .get()
                .await?
        ),
        ["Alice"]
    );
    // A constrained relation counts only the rows it matches; filtered and one-of-many
    // relations their own rows.
    assert_eq!(
        names(
            query()
                .has(User::posts.query(|p| p.filter(Post::votes.lt(4))))
                .get()
                .await?
        ),
        ["Alice"]
    );
    assert_eq!(
        names(query().has_where(User::latest_post, Post::title.eq("A3")).get().await?),
        ["Alice"]
    );
    assert_eq!(
        names(
            query()
                .has_where(User::published_posts, Post::votes.eq(10))
                .get()
                .await?
        ),
        Vec::<String>::new()
    );
    assert_eq!(names(query().has(User::reports).get().await?), ["Alice"]);
    assert_eq!(names(query().has(User::manager).get().await?), ["Bob", "Carol"]);
    assert_eq!(
        names(
            query()
                .has_where(User::roles, RoleUser::level.eq("admin"))
                .get()
                .await?
        ),
        ["Alice"]
    );

    // Ordering by a count.
    assert_eq!(
        names(User::query().order_by(User::posts.count().desc()).get().await?),
        ["Alice", "Bob", "Carol"]
    );

    // Joining through a relation, to filter on the related table.
    assert_eq!(
        Post::query()
            .join_relation(Post::user)
            .filter(User::name.eq("Alice"))
            .count()
            .await?,
        3
    );
    assert_eq!(
        Post::query()
            .join_relation(Post::tags)
            .filter(Tag::name.eq("rust"))
            .pluck(Post::title)
            .await?,
        ["A1"]
    );
    assert_eq!(
        User::query()
            .left_join_relation(User::profile)
            .filter(db::col("rl_profiles.id").is_null())
            .count()
            .await?,
        2
    );
    Ok(())
}

async fn aggregates() -> Result<()> {
    let users = User::query()
        .with_count((User::posts, User::published_posts))
        .with_exists(User::profile)
        .with_sum(User::posts, Post::votes)
        .with_max(User::posts, Post::votes)
        .with_min(User::posts, Post::title)
        .with_avg(User::posts, Post::votes)
        .order_by(User::id)
        .get()
        .await?;
    let [alice, bob, carol] = &users[..] else {
        panic!("three users")
    };

    assert_eq!((alice.posts.count(), bob.posts.count(), carol.posts.count()), (3, 1, 0));
    assert_eq!(alice.published_posts.count(), 2);
    assert!(alice.posts.exists() && !carol.posts.exists());
    assert!(alice.profile.exists() && !bob.profile.exists());
    assert_eq!((alice.posts.sum(Post::votes), carol.posts.sum(Post::votes)), (20, 0));
    assert_eq!(
        (alice.posts.max(Post::votes), carol.posts.max(Post::votes)),
        (Some(10), None)
    );
    assert_eq!(alice.posts.min(Post::title).as_deref(), Some("A1"));
    let avg = alice.posts.avg(Post::votes).expect("an average");
    assert!((avg - 20.0 / 3.0).abs() < 1e-9, "{avg}");
    assert!(!alice.posts.is_loaded());

    // A constrained count counts the rows it matches.
    let posts = Post::query()
        .with_count(Post::comments.query(|c| c.filter(Comment::approved.eq(true))))
        .order_by(Post::id)
        .get()
        .await?;
    assert_eq!(
        posts.iter().map(|p| p.comments.count()).collect::<Vec<_>>(),
        [1, 0, 1, 0]
    );

    // On models already fetched.
    let mut users = User::query().order_by(User::id).get().await?;
    users.load_count(User::posts).await?;
    users.load_sum(User::posts, Post::votes).await?;
    users.load_exists(User::reports).await?;
    assert_eq!(users.iter().map(|u| u.posts.count()).collect::<Vec<_>>(), [3, 1, 0]);
    assert_eq!(users[1].posts.sum(Post::votes), 5);
    assert!(users[0].reports.exists() && !users[1].reports.exists());

    // Counts read from a loaded relation too.
    let mut alice = users.remove(0);
    alice.load(User::roles).await?;
    assert_eq!((alice.roles.count(), alice.roles.exists()), (2, true));
    Ok(())
}

async fn relation_queries() -> Result<()> {
    let alice = User::find_or_fail(1).await?;
    assert_eq!(alice.posts().count().await?, 3);
    assert_eq!(
        alice
            .posts()
            .filter(Post::votes.gt(5) | Post::title.eq("B1"))
            .count()
            .await?,
        2
    );
    assert_eq!(
        alice.latest_post().first().await?.map(|p| p.title),
        Some("A3".to_owned())
    );
    assert_eq!(
        alice.published_posts().order_by(Post::id).pluck(Post::title).await?,
        ["A1", "A3"]
    );
    assert_eq!(alice.reports().count().await?, 2);

    let post = Post::query().filter(Post::title.eq("A1")).sole().await?;
    assert_eq!(post.user().sole().await?.name, "Alice");
    assert_eq!(post.tags().count().await?, 2);
    assert_eq!(
        post.tags().query().order_by(Tag::name.desc()).pluck(Tag::name).await?,
        ["sql", "rust"]
    );

    // A create through a filtered relation sets the columns its filter compares.
    let carol = User::first_where(User::name.eq("Carol")).await?.expect("carol");
    let c1 = create!(carol.published_posts() { title: "C1", votes: 1 }).await?;
    assert!(c1.published);
    assert_eq!(c1.user_id, carol.id);
    let c2 = carol
        .posts()
        .create()
        .set(Post::title, "C2")
        .set(Post::votes, 2)
        .set(Post::published, false)
        .await?;
    assert_eq!(c2.user_id, carol.id);

    // Deleting through a relation query.
    assert_eq!(carol.posts().filter(Post::votes.lt(3)).delete().await?, 2);
    Ok(())
}

async fn join_table_writes() -> Result<()> {
    let post = Post::query().filter(Post::title.eq("A1")).sole().await?;
    let tags = Tag::query().order_by(Tag::id).get().await?;
    let [rust, sql, web] = &tags[..] else {
        panic!("three tags")
    };
    let tag_names =
        async |post: &Post| -> Result<Vec<String>> { post.tags().query().order_by(Tag::id).pluck(Tag::name).await };

    let changes = post.tags().sync([sql, web]).await?;
    assert_eq!(
        (changes.attached, changes.detached, changes.updated),
        (vec![web.id], vec![rust.id], vec![])
    );
    assert_eq!(tag_names(&post).await?, ["sql", "web"]);

    let changes = post.tags().toggle([rust.id, web.id]).await?;
    assert_eq!((changes.attached, changes.detached), (vec![rust.id], vec![web.id]));
    assert_eq!(tag_names(&post).await?, ["rust", "sql"]);

    assert_eq!(post.tags().detach(rust).await?, 1);
    assert_eq!(post.tags().detach_all().await?, 1);
    post.tags().attach(&vec![rust.id, sql.id]).await?;
    assert_eq!(post.tags().count().await?, 2);

    // A create through a many-to-many relation links the new model.
    let new = create!(post.tags() { name: "new" }).await?;
    assert_eq!(tag_names(&post).await?, ["rust", "sql", "new"]);
    assert_eq!(new.name, "new");

    // Several creates run in one transaction and return the models in order; a failure writes
    // none of them.
    let many = create!([post.tags() { name: "one" }, post.tags() { name: "two" }]).await?;
    assert_eq!(many.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["one", "two"]);
    post.tags().create_many([Tag::create().set(Tag::name, "three")]).await?;
    assert_eq!(tag_names(&post).await?, ["rust", "sql", "new", "one", "two", "three"]);
    let failed = create!([
        post.tags() { name: "four" },
        post.tags() { id: many[0].id, name: "taken" },
    ])
    .await;
    assert!(failed.is_err());
    assert!(Tag::first_where(Tag::name.eq("four")).await?.is_none());
    assert_eq!(post.tags().count().await?, 6);

    let before = post.comments().count().await?;
    let comments = post
        .comments()
        .create_many([
            Comment::create().set(Comment::body, "First"),
            Comment::create().set(Comment::body, "Second"),
        ])
        .await?;
    assert!(comments.iter().all(|c| c.post_id == post.id));
    assert_eq!(post.comments().count().await?, before + 2);

    // Join-row columns, and a filtered relation's writes.
    let roles = Role::query().order_by(Role::id).get().await?;
    let [admin, editor] = &roles[..] else {
        panic!("two roles")
    };
    let bob = User::first_where(User::name.eq("Bob")).await?.expect("bob");
    bob.admin_roles().attach(admin).await?;
    let mut bob = bob;
    bob.load((User::roles.query(|r| r.order_by(Role::id)), User::admin_roles))
        .await?;
    assert_eq!(
        bob.roles
            .iter()
            .map(|r| (r.name.as_str(), r.join.level.as_str()))
            .collect::<Vec<_>>(),
        [("admin", "admin"), ("editor", "member")]
    );
    assert_eq!(bob.admin_roles.len(), 1);
    assert_eq!(
        bob.roles().update_join_row(editor, values! { level: "owner" }).await?,
        1
    );
    let changes = bob.admin_roles().sync(Vec::<i64>::new()).await?;
    assert_eq!(changes.detached, [admin.id]);
    bob.load(User::roles).await?;
    assert_eq!(
        bob.roles
            .iter()
            .map(|r| (r.name.as_str(), r.join.level.as_str()))
            .collect::<Vec<_>>(),
        [("editor", "owner")]
    );

    // The inverse relation reads the same join rows.
    let mut admin = admin.clone();
    admin.load(Role::users).await?;
    assert_eq!(
        admin.users.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["Alice"]
    );

    // A failed sync changes nothing.
    let users_before = admin.users().count().await?;
    let failed = admin.users().sync([(3_i64, values! { missing_column: 1 })]).await;
    assert!(failed.is_err());
    assert_eq!(admin.users().count().await?, users_before);

    // `attach_missing` links the missing, updates the given join values of the linked, and
    // unlinks nothing.
    let alice = User::first_where(User::name.eq("Alice")).await?.expect("alice");
    let carol = User::first_where(User::name.eq("Carol")).await?.expect("carol");
    let changes = admin
        .users()
        .attach_missing([
            (alice.id, values! { level: "owner" }),
            (bob.id, values! { level: "admin" }),
        ])
        .await?;
    assert_eq!(
        (changes.attached, changes.detached, changes.updated),
        (vec![bob.id], vec![], vec![alice.id])
    );
    let changes = admin.users().attach_missing([alice.id, carol.id]).await?;
    assert_eq!(
        (changes.attached, changes.detached, changes.updated),
        (vec![carol.id], vec![], vec![])
    );
    admin.load(Role::users.query(|q| q.order_by(User::id))).await?;
    assert_eq!(
        admin
            .users
            .iter()
            .map(|u| (u.name.as_str(), u.join.level.as_str()))
            .collect::<Vec<_>>(),
        [("Alice", "owner"), ("Bob", "admin"), ("Carol", "member")]
    );
    Ok(())
}

async fn assigning_parents() -> Result<()> {
    let carol = User::first_where(User::name.eq("Carol")).await?.expect("carol");
    let mut post = Post::query().filter(Post::title.eq("B1")).sole().await?;
    update!(post { user: &carol, votes += 1 }).await?;
    assert_eq!(
        (post.user_id, post.user.name.as_str(), post.votes),
        (carol.id, "Carol", 6)
    );
    let stored = Post::query().with(Post::user).find(post.id).await?.expect("post");
    assert_eq!((stored.user.name.as_str(), stored.votes), ("Carol", 6));

    let mut bob = User::first_where(User::name.eq("Bob")).await?.expect("bob");
    update!(bob { manager: None }).await?;
    assert_eq!((bob.manager_id, bob.manager.as_ref()), (None, None));
    assert_eq!(User::find_or_fail(bob.id).await?.manager_id, None);

    // A parent's creates assign through `set` as well.
    let post = Post::create()
        .set(Post::user, &bob)
        .set(Post::title, "B2")
        .set(Post::votes, 0)
        .set(Post::published, false)
        .await?;
    assert_eq!((post.user_id, post.user.name.as_str()), (bob.id, "Bob"));
    Ok(())
}
