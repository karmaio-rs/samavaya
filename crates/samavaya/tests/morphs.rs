//! Polymorphic relations: `#[derive(Morph)]` enums, `MorphType` columns, `MorphTo` loads,
//! conditions and writes, and `MorphOne`/`MorphMany` queries, loads and creates.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya::db::{self, Table};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{
    BelongsTo, HasMany, HasManyThrough, Load, Morph, MorphKey, MorphMany, MorphOne, MorphRelation, MorphTo,
    MorphToMany, MorphType, MorphedByMany, create, model, update,
};
use samavaya::{Error, Result};

#[derive(Morph)]
pub enum Commentable {
    Post(Post),
    Video(Video),
}

#[derive(Morph)]
pub enum Imageable {
    Post(Post),
    Video(Video),
}

#[derive(Morph)]
pub enum Taggable {
    Post(Post),
    Video(Video),
}

/// A row of the polymorphic join table.
#[derive(Table, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[samavaya(table = "mo_taggables")]
pub struct Tagging {
    pub tag_id: i64,
    pub taggable: MorphKey<Taggable>,
}

#[model(table = "mo_tags")]
pub struct Tag {
    pub id: i64,
    pub name: String,

    #[samavaya(morph = Tagging::taggable)]
    pub posts: MorphedByMany<Post, Tagging>,
    #[samavaya(morph = Tagging::taggable)]
    pub videos: MorphedByMany<Video, Tagging>,
}

#[model(table = "mo_authors")]
pub struct Author {
    pub id: i64,
    pub name: String,

    pub posts: HasMany<Post>,
    #[samavaya(through(Author::posts, Post::comments))]
    pub post_comments: HasManyThrough<Comment>,
}

#[model(table = "mo_posts")]
pub struct Post {
    pub id: i64,
    pub author_id: i64,
    pub title: String,

    pub author: BelongsTo<Author>,
    #[samavaya(morph = Comment::commentable)]
    pub comments: MorphMany<Comment>,
    #[samavaya(morph = Comment::commentable, latest_of_many)]
    pub latest_comment: MorphOne<Option<Comment>>,
    #[samavaya(morph = Image::imageable)]
    pub image: MorphOne<Option<Image>>,
    #[samavaya(morph = Tagging::taggable)]
    pub tags: MorphToMany<Tag, Tagging>,
}

#[model(table = "mo_videos", morph = "clip")]
pub struct Video {
    pub id: i64,
    pub title: String,

    #[samavaya(morph = Comment::commentable)]
    pub comments: MorphMany<Comment>,
    #[samavaya(morph = Tagging::taggable)]
    pub tags: MorphToMany<Tag, Tagging>,
}

#[model(table = "mo_comments")]
pub struct Comment {
    pub id: i64,
    pub body: String,
    pub commentable_type: MorphType<Commentable>,
    pub commentable_id: i64,

    pub commentable: MorphTo<Commentable>,
}

#[model(table = "mo_images")]
pub struct Image {
    pub id: i64,
    pub url: String,
    pub imageable_type: Option<MorphType<Imageable>>,
    pub imageable_id: Option<i64>,

    pub imageable: MorphTo<Option<Imageable>>,
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-morphs-{}.db", std::process::id()));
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

const DROP: &str = "DROP TABLE IF EXISTS mo_authors; DROP TABLE IF EXISTS mo_posts; DROP TABLE IF EXISTS mo_videos; \
                    DROP TABLE IF EXISTS mo_comments; DROP TABLE IF EXISTS mo_images; DROP TABLE IF EXISTS mo_tags; DROP TABLE IF EXISTS mo_taggables";

async fn execute(sql: String) -> Result<()> {
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn polymorphic_relations_read_and_write_both_columns() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("morphs-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, scenario()).await;
            let _ = db::using_connection(&name, execute(DROP.to_owned())).await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

fn bodies(comments: &[Comment]) -> Vec<&str> {
    comments.iter().map(|comment| comment.body.as_str()).collect()
}

async fn scenario() -> Result<()> {
    let id = match db::default_connection()?.kind() {
        AnyKind::Postgres => "BIGSERIAL PRIMARY KEY",
        AnyKind::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
        _ => "INTEGER PRIMARY KEY AUTOINCREMENT",
    };
    execute(format!(
        "{DROP}; \
         CREATE TABLE mo_authors (id {id}, name VARCHAR(50) NOT NULL); \
         CREATE TABLE mo_posts (id {id}, author_id BIGINT NOT NULL, title VARCHAR(50) NOT NULL); \
         CREATE TABLE mo_videos (id {id}, title VARCHAR(50) NOT NULL); \
         CREATE TABLE mo_comments (id {id}, body VARCHAR(50) NOT NULL, commentable_type VARCHAR(20) NOT NULL, \
         commentable_id BIGINT NOT NULL); \
         CREATE TABLE mo_images (id {id}, url VARCHAR(50) NOT NULL, imageable_type VARCHAR(20), imageable_id BIGINT); \
         CREATE TABLE mo_tags (id {id}, name VARCHAR(50) NOT NULL); \
         CREATE TABLE mo_taggables (tag_id BIGINT NOT NULL, taggable_type VARCHAR(20) NOT NULL, \
         taggable_id BIGINT NOT NULL)"
    ))
    .await?;

    // A post and a video with the same key, so only the type tells their rows apart.
    let ada = create!(Author { name: "Ada" }).await?;
    let post = create!(Post {
        author_id: ada.id,
        title: "Hello"
    })
    .await?;
    let video = create!(Video { title: "Clip" }).await?;
    assert_eq!(post.id, video.id);
    assert_eq!(<Commentable as Morph>::NAMES, ["post", "clip"]);

    // Creates through the relation set both columns.
    let first = create!(post.comments() { body: "first" }).await?;
    let second = create!(post.comments() { body: "second" }).await?;
    assert!(first.commentable_type.is::<Post>());
    assert_eq!((first.commentable_type.name(), first.commentable_id), ("post", post.id));
    let on_video = create!(video.comments() { body: "on video" }).await?;
    assert_eq!(on_video.commentable_type, MorphType::of::<Video>());

    // Assigning a model sets both columns and the relation.
    let assigned = create!(Comment {
        body: "assigned",
        commentable: &video
    })
    .await?;
    assert_eq!(
        (assigned.commentable_type.name(), assigned.commentable_id),
        ("clip", video.id)
    );
    assert!(matches!(&*assigned.commentable, Commentable::Video(v) if v.id == video.id));
    let stored: Vec<(String,)> = db::table("mo_comments")
        .select("commentable_type")
        .order_by("id")
        .get()
        .await?;
    assert_eq!(
        stored.into_iter().map(|(name,)| name).collect::<Vec<_>>(),
        ["post", "post", "clip", "clip"]
    );

    // The type condition keeps the post's and the video's rows apart.
    assert_eq!(
        bodies(&post.comments().order_by(Comment::id).get().await?),
        ["first", "second"]
    );
    assert_eq!(
        bodies(&video.comments().order_by(Comment::id).get().await?),
        ["on video", "assigned"]
    );
    assert_eq!(post.latest_comment().first().await?.map(|c| c.id), Some(second.id));

    // `MorphTo` loads one query per type, with nested loads per type.
    let comments = Comment::query()
        .order_by(Comment::id)
        .with(Comment::commentable.morph_with(Post::author))
        .get()
        .await?;
    let kinds: Vec<&str> = comments.iter().map(|c| c.commentable.morph_name()).collect();
    assert_eq!(kinds, ["post", "post", "clip", "clip"]);
    match &*comments[0].commentable {
        Commentable::Post(loaded) => assert_eq!(loaded.author.name, "Ada"),
        other => panic!("expected a post, found {other:?}"),
    }
    assert!(matches!(first.commentable().first().await?, Some(Commentable::Post(p)) if p.id == post.id));
    let mut loaded = Comment::query().order_by(Comment::id).get().await?;
    loaded.load(Comment::commentable).await?;
    assert!(matches!(&*loaded[3].commentable, Commentable::Video(_)));

    // Conditions over the relation, one type, or one model.
    let on_hello = Comment::query()
        .has_where(Comment::commentable.of::<Post>(), Post::title.eq("Hello"))
        .count()
        .await?;
    assert_eq!(on_hello, 2);
    let on_video = Comment::query().filter(Comment::commentable.is(&video)).count().await?;
    assert_eq!(on_video, 2);
    let either = Comment::query()
        .filter(
            Comment::commentable.of::<Video>().exists_where(Video::title.eq("Clip"))
                | Comment::commentable.of::<Post>().exists_where(Post::title.eq("nope")),
        )
        .count()
        .await?;
    assert_eq!(either, 2);
    assert_eq!(Comment::query().has(Comment::commentable).count().await?, 4);

    // `MorphOne` and `MorphMany` load, count and condition like `has_*` relations.
    let posts = Post::query()
        .with((Post::comments, Post::latest_comment, Post::image))
        .with_count(Post::comments)
        .get()
        .await?;
    assert_eq!(bodies(&posts[0].comments), ["first", "second"]);
    assert_eq!(posts[0].comments.count(), 2);
    assert_eq!(posts[0].latest_comment.as_ref().map(|c| c.id), Some(second.id));
    assert!(posts[0].image.is_none());
    assert_eq!(Video::query().has(Video::comments).count().await?, 1);
    assert_eq!(ada.post_comments().count().await?, 2);

    // A nullable `MorphTo`, constrained per type.
    let image = create!(Image {
        url: "a.png",
        imageable: Some(&post)
    })
    .await?;
    let orphan = create!(Image { url: "b.png" }).await?;
    let images = Image::query().order_by(Image::id).with(Image::imageable).get().await?;
    assert!(matches!(&*images[0].imageable, Some(Imageable::Post(_))));
    assert!(images[1].imageable.is_none());
    let constrained = Image::query()
        .filter(Image::id.eq(image.id))
        .with(Image::imageable.query::<Post>(|q| q.filter(Post::title.eq("nope"))))
        .first()
        .await?
        .expect("the image");
    assert!(constrained.imageable.is_none());
    assert_eq!(post.image().first().await?.map(|i| i.id), Some(image.id));
    let _ = orphan;

    // A polymorphic join table: the type keeps the post's and the video's join rows apart.
    let red = create!(Tag { name: "red" }).await?;
    let blue = create!(Tag { name: "blue" }).await?;
    post.tags().attach([&red, &blue]).await?;
    video.tags().attach(&red).await?;
    let names = |tags: &[Tag]| tags.iter().map(|tag| tag.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&post.tags().query().order_by(Tag::id).get().await?),
        ["red", "blue"]
    );
    assert_eq!(names(&video.tags().get().await?), ["red"]);
    assert_eq!((red.posts().count().await?, red.videos().count().await?), (1, 1));
    assert_eq!(blue.videos().count().await?, 0);
    let stored: Vec<(String,)> = db::table("mo_taggables")
        .select("taggable_type")
        .order_by("taggable_type")
        .get()
        .await?;
    assert_eq!(
        stored.into_iter().map(|(name,)| name).collect::<Vec<_>>(),
        ["clip", "post", "post"]
    );

    let posts = Post::query().with(Post::tags).get().await?;
    assert!(posts[0].tags.iter().all(|tag| tag.join.taggable == MorphKey::of(&post)));
    let tags = Tag::query()
        .order_by(Tag::id)
        .with((Tag::posts, Tag::videos))
        .with_count(Tag::videos)
        .get()
        .await?;
    assert_eq!((tags[0].posts.len(), tags[0].videos.count()), (1, 1));
    assert!(tags[0].videos[0].join.taggable.is::<Video>());
    assert_eq!(Tag::query().has(Tag::videos).count().await?, 1);
    assert_eq!(Video::query().has(Video::tags).count().await?, 1);

    // Writes keep to the type: syncing the video's tags leaves the post's alone.
    let changes = video.tags().sync([&blue]).await?;
    assert_eq!((changes.attached, changes.detached), (vec![blue.id], vec![red.id]));
    assert_eq!(
        names(&post.tags().query().order_by(Tag::id).get().await?),
        ["red", "blue"]
    );
    let green = create!(post.tags() { name: "green" }).await?;
    assert_eq!(green.posts().count().await?, 1);
    assert_eq!(green.videos().count().await?, 0);
    assert_eq!(post.tags().detach_all().await?, 3);
    assert_eq!(names(&video.tags().get().await?), ["blue"]);
    blue.videos().detach(&video).await?;
    assert_eq!(Tagging::query().count().await?, 0);

    // Nested creates: a `MorphTo` parent first, polymorphic children after.
    let reply = create!(Comment {
        body: "On a new clip",
        commentable: Video { title: "Clip" }
    })
    .await?;
    assert_eq!(reply.commentable_type, MorphType::of::<Video>());
    assert!(matches!(&*reply.commentable, Commentable::Video(v) if v.id == reply.commentable_id && v.title == "Clip"));
    // As does a create given as the parent.
    let reply = create!(Comment {
        body: "On a built clip",
        commentable: create!(Video { title: "Built clip" })
    })
    .await?;
    assert_eq!(reply.commentable_type, MorphType::of::<Video>());
    assert!(
        matches!(&*reply.commentable, Commentable::Video(v) if v.id == reply.commentable_id && v.title == "Built clip")
    );
    // Polymorphic children from a list.
    let listed = create!(Video { title: "Listed" })
        .children(Video::comments, ["a", "b"].map(|body| create!(Comment { body, .. })))
        .children(Video::tags, [create!(Tag { name: "listed" })])
        .await?;
    assert!(
        listed
            .comments
            .iter()
            .all(|c| c.commentable_type == MorphType::of::<Video>())
    );
    assert_eq!((listed.comments().count().await?, listed.tags.len()), (2, 1));
    let nested = create!(Post {
        title: "Nested",
        author: Author { name: "Nell" },
        comments: [Comment { body: "c1" }, Comment { body: "c2" }],
        image: Image { url: "nested.png" },
        tags: [Tag { name: "nested" }],
    })
    .await?;
    assert_eq!(nested.author.name, "Nell");
    assert_eq!(
        nested
            .comments
            .iter()
            .map(|c| (c.commentable_type, c.commentable_id))
            .collect::<Vec<_>>(),
        [(MorphType::of::<Post>(), nested.id); 2]
    );
    assert_eq!(nested.image.as_ref().map(|i| i.url.as_str()), Some("nested.png"));
    // Each child holds its parent in its `MorphTo` field.
    assert!(matches!(&*nested.comments[0].commentable, Commentable::Post(p) if p.id == nested.id));
    let image = nested.image.as_ref().expect("an image");
    assert!(matches!(&*image.imageable, Some(Imageable::Post(p)) if p.title == "Nested"));
    assert_eq!(
        names(&nested.tags.iter().map(|t| t.model().clone()).collect::<Vec<_>>()),
        ["nested"]
    );
    let tag = create!(Tag {
        name: "both",
        posts: [Post {
            title: "Tagged",
            author_id: nested.author_id
        }],
        videos: [Video { title: "Tagged clip" }],
    })
    .await?;
    assert_eq!(
        (tag.posts[0].title.as_str(), tag.videos[0].title.as_str()),
        ("Tagged", "Tagged clip")
    );

    // Updating the relation changes both columns.
    let mut moved = first.clone();
    update!(moved { commentable: &video }).await?;
    assert_eq!(moved.commentable_type, MorphType::of::<Video>());
    assert_eq!(video.comments().count().await?, 3);
    assert_eq!(post.comments().count().await?, 1);

    // A required `MorphTo` whose row is gone fails to load.
    Post::query().filter(Post::id.eq(post.id)).delete().await?;
    assert_eq!(Comment::query().doesnt_have(Comment::commentable).count().await?, 1);
    let error = Comment::query().with(Comment::commentable).get().await.unwrap_err();
    assert!(matches!(error, Error::ModelNotFound { model: "post", .. }), "{error}");

    // A type column holding another name doesn't decode.
    execute(format!(
        "INSERT INTO mo_comments (body, commentable_type, commentable_id) VALUES ('odd', 'song', {})",
        video.id
    ))
    .await?;
    assert!(Comment::query().get().await.is_err());
    Ok(())
}
