//! Backend-specific features: `RETURNING`, Postgres's `DISTINCT ON`, lock strengths and array
//! columns, full-text search, MySQL's index hints and inserts that replace rows.
//!
//! The portable parts run against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set; the Postgres parts need
//! `SAMAVAYA_POSTGRES_URL`.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya::db::{self, Builder, col};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::postgres::Postgres;
use samavaya::model::{HasMany, create, model};
use samavaya::{Dialect, Error, FromRow, Result, values};

#[model(table = "bs_notes")]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub votes: i64,
}

#[model(table = "bs_articles", db = Postgres)]
pub struct Article {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    pub tags: Vec<String>,
}

/// Batched loads bind their keys as one array on Postgres: integer keys here, text keys through
/// `handle`, on a static backend and through `Any`.
#[model(table = "bs_writers", db = Postgres)]
pub struct Writer {
    pub id: i64,
    pub handle: String,
    #[samavaya(foreign_key = "author_id")]
    pub articles: HasMany<Article>,
    #[samavaya(foreign_key = "writer_handle", local_key = "handle")]
    pub essays: HasMany<Essay>,
}

#[model(table = "bs_essays", db = Postgres)]
pub struct Essay {
    pub id: i64,
    pub writer_handle: String,
}

#[model(table = "bs_writers")]
pub struct Penname {
    pub id: i64,
    pub handle: String,
    #[samavaya(foreign_key = "writer_handle", local_key = "handle")]
    pub essays: HasMany<Draft>,
}

#[model(table = "bs_essays")]
pub struct Draft {
    pub id: i64,
    pub writer_handle: String,
}

#[model(table = "bs_settings")]
pub struct Setting {
    pub id: i64,
    pub name: String,
    pub value: String,
    #[samavaya(db_default)]
    pub note: String,
}

#[derive(FromRow, Debug, PartialEq)]
struct Titled {
    id: i64,
    title: String,
}

#[test]
fn backend_specific_sql() {
    let pg = |query: Builder<Article, Postgres>| query.to_sql(Dialect::Postgres).unwrap();
    assert_eq!(
        pg(Article::query()
            .distinct_on([Article::author_id])
            .order_by(Article::author_id)
            .order_by(Article::id.desc())),
        r#"SELECT DISTINCT ON ("bs_articles"."author_id") "bs_articles".* FROM "bs_articles" ORDER BY "bs_articles"."author_id", "bs_articles"."id" DESC"#
    );
    assert_eq!(
        pg(Article::query().filter(Article::tags.contains(["rust"]) & Article::tags.includes("db"))),
        r#"SELECT "bs_articles".* FROM "bs_articles" WHERE "bs_articles"."tags" @> $1 AND $2 = ANY("bs_articles"."tags")"#
    );
    assert_eq!(
        pg(Article::query().lock_for_no_key_update().skip_locked()),
        r#"SELECT "bs_articles".* FROM "bs_articles" FOR NO KEY UPDATE SKIP LOCKED"#
    );
    assert_eq!(
        pg(Article::query()
            .join("bs_notes", col("bs_notes.id").eq(col("bs_articles.id")))
            .lock_for_key_share()
            .lock_of(["bs_articles"])),
        r#"SELECT "bs_articles".* FROM "bs_articles" INNER JOIN "bs_notes" ON "bs_notes"."id" = "bs_articles"."id" FOR KEY SHARE OF "bs_articles""#
    );

    // Index hints reach MySQL only.
    let hinted = Note::query()
        .use_index(["bs_notes_votes_index"])
        .ignore_index(["PRIMARY"])
        .filter(Note::votes.gt(1));
    assert_eq!(
        hinted.to_sql(Dialect::MySql).unwrap(),
        "SELECT `bs_notes`.* FROM `bs_notes` USE INDEX (`bs_notes_votes_index`) IGNORE INDEX (`PRIMARY`) WHERE `bs_notes`.`votes` > ?"
    );
    assert_eq!(
        hinted.to_sql(Dialect::Sqlite).unwrap(),
        r#"SELECT "bs_notes".* FROM "bs_notes" WHERE "bs_notes"."votes" > ?"#
    );

    let search = db::search([Note::title], "rust async");
    let query = Note::query().filter(search.clone()).order_by(search.relevance().desc());
    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT "bs_notes".* FROM "bs_notes" WHERE to_tsvector('english', "bs_notes"."title") @@ plainto_tsquery('english', $1) ORDER BY CAST(ts_rank(to_tsvector('english', "bs_notes"."title"), plainto_tsquery('english', $2)) AS DOUBLE PRECISION) DESC"#
    );
    assert_eq!(
        query.to_sql(Dialect::MySql).unwrap(),
        "SELECT `bs_notes`.* FROM `bs_notes` WHERE MATCH (`bs_notes`.`title`) AGAINST (?) ORDER BY CAST(MATCH (`bs_notes`.`title`) AGAINST (?) AS DOUBLE) DESC"
    );
    assert!(matches!(
        query.to_sql(Dialect::Sqlite),
        Err(Error::Unsupported {
            what: "full-text search",
            dialect: Dialect::Sqlite
        })
    ));
    let several = db::search(["title", "body"], "x").language("simple").websearch();
    assert_eq!(
        db::table("docs").filter(several).to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT * FROM "docs" WHERE to_tsvector('simple', coalesce("title", '') || ' ' || coalesce("body", '')) @@ websearch_to_tsquery('simple', $1)"#
    );
    let boolean = db::search(["title", "body"], "+rust").boolean();
    assert!(matches!(
        db::table("docs").filter(boolean).to_sql(Dialect::Postgres),
        Err(Error::Unsupported {
            dialect: Dialect::Postgres,
            ..
        })
    ));
    let bad = db::search(["title"], "x").language("english'; --");
    assert!(matches!(
        db::table("docs").filter(bad).to_sql(Dialect::Postgres),
        Err(Error::InvalidQuery(_))
    ));
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// SQLite, in a file of the test's own, and the configured servers.
fn targets(test: &str) -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-{test}-{}.db", std::process::id()));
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

async fn execute(sql: String) -> Result<()> {
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn writes_return_rows_and_text_is_searched() {
    for (kind, url) in targets("backend-specific") {
        run(async {
            let name = format!("backend-specific-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                let kind = db::default_connection()?.kind();
                let (id, text) = match kind {
                    AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT"),
                    AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(200)"),
                    _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
                };
                let fulltext = if kind == AnyKind::MySql {
                    ", FULLTEXT (title)"
                } else {
                    ""
                };
                execute(format!(
                    "DROP TABLE IF EXISTS bs_notes; \
                     CREATE TABLE bs_notes (id {id}, title {text} NOT NULL, votes BIGINT NOT NULL{fulltext})"
                ))
                .await?;
                returning().await?;
                full_text().await
            })
            .await;
            let _ = db::query!("DROP TABLE IF EXISTS bs_notes")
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

/// The connection's dialect: MariaDB tells itself apart by its version.
async fn dialect() -> Result<Dialect> {
    Ok(match db::default_connection()?.kind() {
        AnyKind::Postgres => Dialect::Postgres,
        AnyKind::MySql => {
            let version: Option<String> = db::query!("SELECT VERSION()").value().await?;
            if version.unwrap_or_default().contains("MariaDB") {
                Dialect::MariaDb
            } else {
                Dialect::MySql
            }
        }
        _ => Dialect::Sqlite,
    })
}

async fn returning() -> Result<()> {
    let dialect = dialect().await?;
    let notes = db::table("bs_notes");

    let inserted = notes
        .insert_returning::<Titled>([
            values! { title: "first", votes: 1 },
            values! { title: "second", votes: 2 },
        ])
        .await;
    if dialect == Dialect::MySql {
        assert!(
            matches!(
                inserted,
                Err(Error::Unsupported {
                    dialect: Dialect::MySql,
                    ..
                })
            ),
            "{inserted:?}"
        );
        notes
            .insert([
                values! { title: "first", votes: 1 },
                values! { title: "second", votes: 2 },
            ])
            .await?;
    } else {
        let inserted = inserted?;
        assert_eq!(
            inserted.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    // A model query returns models; a selection picks the returned columns.
    let updated = Note::query()
        .filter(Note::votes.ge(2))
        .update_returning(values! { votes: col("votes") + 10 })
        .await;
    match dialect {
        Dialect::MySql | Dialect::MariaDb => {
            assert!(matches!(updated, Err(Error::Unsupported { .. })), "{updated:?}");
        }
        _ => {
            let updated = updated?;
            assert_eq!(
                updated.iter().map(|n| (n.title.as_str(), n.votes)).collect::<Vec<_>>(),
                [("second", 12)]
            );
            let titles = notes
                .clone()
                .select(["title"])
                .filter(col("votes").eq(1))
                .update_returning::<(String,)>(values! { votes: 5 })
                .await?;
            assert_eq!(titles, [("first".to_owned(),)]);
        }
    }

    let deleted = Note::query().filter(Note::title.eq("first")).delete_returning().await;
    if dialect == Dialect::MySql {
        assert!(matches!(deleted, Err(Error::Unsupported { .. })), "{deleted:?}");
    } else {
        assert_eq!(deleted?.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), ["first"]);
        assert_eq!(Note::query().count().await?, 1);
    }
    notes.truncate().await
}

async fn full_text() -> Result<()> {
    let dialect = dialect().await?;
    for (title, votes) in [
        ("Rust async runtimes compared", 1),
        ("Running a database in production", 2),
        ("Async Rust on io_uring", 3),
        ("Gardening for beginners", 4),
        ("Why Java and Rust differ", 5),
    ] {
        create!(Note { title, votes }).await?;
    }
    let titles = |notes: Vec<Note>| notes.into_iter().map(|n| n.title).collect::<Vec<_>>();
    let search = db::search([Note::title], "rust async");
    let found = Note::query().filter(search.clone()).order_by(Note::id).get().await;

    match dialect {
        Dialect::Sqlite => {
            assert!(
                matches!(
                    found,
                    Err(Error::Unsupported {
                        what: "full-text search",
                        ..
                    })
                ),
                "{found:?}"
            );
        }
        Dialect::Postgres => {
            // Both words, stemmed and in any order.
            assert_eq!(
                titles(found?),
                ["Rust async runtimes compared", "Async Rust on io_uring"]
            );
            let stemmed = Note::query().filter(db::search([Note::title], "run")).get().await?;
            assert_eq!(titles(stemmed), ["Running a database in production"]);
            let excluded = Note::query()
                .filter(db::search([Note::title], "rust -java").websearch())
                .order_by(Note::id)
                .get()
                .await?;
            assert_eq!(
                titles(excluded),
                ["Rust async runtimes compared", "Async Rust on io_uring"]
            );
            let phrase = Note::query()
                .filter(db::search([Note::title], "async rust").phrase())
                .get()
                .await?;
            assert_eq!(titles(phrase), ["Async Rust on io_uring"]);
            let simple = Note::query()
                .filter(db::search([Note::title], "gardening").language("simple"))
                .get()
                .await?;
            assert_eq!(titles(simple), ["Gardening for beginners"]);
            ranked(search).await?;
        }
        Dialect::MySql | Dialect::MariaDb => {
            // Natural language mode matches either word, best matches first.
            let found = found?;
            assert_eq!(found.len(), 3, "{found:?}");
            let required = Note::query()
                .filter(db::search([Note::title], "+rust +async").boolean())
                .order_by(Note::id)
                .get()
                .await?;
            assert_eq!(
                titles(required),
                ["Rust async runtimes compared", "Async Rust on io_uring"]
            );
            let excluded = Note::query()
                .filter(db::search([Note::title], "+rust -java").boolean())
                .order_by(Note::id)
                .get()
                .await?;
            assert_eq!(
                titles(excluded),
                ["Rust async runtimes compared", "Async Rust on io_uring"]
            );
            let phrase = Note::query()
                .filter(db::search([Note::title], "x").phrase())
                .get()
                .await;
            assert!(matches!(phrase, Err(Error::Unsupported { .. })), "{phrase:?}");
            ranked(search).await?;
        }
        _ => unreachable!("an unknown dialect"),
    }
    Ok(())
}

/// The relevance score selects and orders: a title with both words ranks above one with either.
async fn ranked(search: db::Search) -> Result<()> {
    let ranked: Vec<(String, f64)> = db::table("bs_notes")
        .select((col("title"), search.relevance().alias("score")))
        .filter(search.clone())
        .order_by(search.relevance().desc())
        .order_by("id")
        .get()
        .await?;
    assert!(ranked.len() >= 2, "{ranked:?}");
    assert!(ranked[0].1 >= ranked[ranked.len() - 1].1);
    assert!(ranked[0].0.to_lowercase().contains("rust"));
    Ok(())
}

#[test]
fn postgres_queries() {
    let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") else {
        return;
    };
    run(async {
        db::register("backend-specific-pg-only", AnyPool::connect(&url).await.unwrap());
        let result = db::using_connection("backend-specific-pg-only", async {
            execute(
                "DROP TABLE IF EXISTS bs_articles; DROP TABLE IF EXISTS bs_writers; DROP TABLE IF EXISTS bs_essays; \
                 CREATE TABLE bs_articles (id BIGSERIAL PRIMARY KEY, author_id BIGINT NOT NULL, \
                 title TEXT NOT NULL, tags TEXT[] NOT NULL); \
                 CREATE TABLE bs_writers (id BIGSERIAL PRIMARY KEY, handle VARCHAR(50) NOT NULL); \
                 CREATE TABLE bs_essays (id BIGSERIAL PRIMARY KEY, writer_handle VARCHAR(50) NOT NULL)"
                    .to_owned(),
            )
            .await?;
            postgres().await
        })
        .await;
        let _ = db::query!(
            "DROP TABLE IF EXISTS bs_articles; DROP TABLE IF EXISTS bs_writers; DROP TABLE IF EXISTS bs_essays"
        )
        .connection("backend-specific-pg-only")
        .unprepared()
        .await;
        db::unregister("backend-specific-pg-only").unwrap().close();
        result.unwrap();
    });
}

async fn postgres() -> Result<()> {
    for (author_id, title, tags) in [
        (1, "One", vec!["rust", "db"]),
        (1, "Two", vec!["rust"]),
        (2, "Three", vec!["db", "sql"]),
        (2, "Four", vec![]),
        (3, "Five", vec!["sql"]),
    ] {
        let tags: Vec<String> = tags.into_iter().map(String::from).collect();
        create!(Article { author_id, title, tags }).await?;
    }
    let titles = |articles: Vec<Article>| articles.into_iter().map(|a| a.title).collect::<Vec<_>>();
    let query = || Article::query().order_by(Article::id);

    assert_eq!(
        titles(query().filter(Article::tags.contains(["rust", "db"])).get().await?),
        ["One"]
    );
    assert_eq!(
        titles(query().filter(Article::tags.contained_by(["db", "sql"])).get().await?),
        ["Three", "Four", "Five"]
    );
    assert_eq!(
        titles(query().filter(Article::tags.overlaps(["db", "go"])).get().await?),
        ["One", "Three"]
    );
    assert_eq!(
        titles(query().filter(Article::tags.includes("sql")).get().await?),
        ["Three", "Five"]
    );

    // Each author's latest article.
    let latest = Article::query()
        .distinct_on([Article::author_id])
        .order_by(Article::author_id)
        .order_by(Article::id.desc())
        .get()
        .await?;
    assert_eq!(titles(latest), ["Two", "Four", "Five"]);

    // A narrowed `Any` query gets the same methods.
    let narrowed: Vec<(i64,)> = db::table("bs_articles")
        .select(["author_id"])
        .narrow::<Postgres>()
        .distinct_on(["author_id"])
        .order_by("author_id")
        .get()
        .await?;
    assert_eq!(narrowed, [(1,), (2,), (3,)]);

    // Lock strengths run inside a transaction.
    db::transaction(async |_| {
        let locked = Article::query()
            .filter(Article::author_id.eq(1))
            .lock_for_no_key_update()
            .get()
            .await?;
        assert_eq!(locked.len(), 2);
        let shared = Article::query()
            .lock_for_key_share()
            .lock_of(["bs_articles"])
            .get()
            .await?;
        assert_eq!(shared.len(), 5);
        Ok(())
    })
    .await?;

    // Batched loads with an array of keys.
    for handle in ["plain", "quo\"te", "back\\slash", "comma,{brace}"] {
        create!(Writer { handle }).await?;
        create!(Essay { writer_handle: handle }).await?;
        create!(Essay { writer_handle: handle }).await?;
    }
    let writers = Writer::query()
        .with((Writer::articles, Writer::essays))
        .order_by(Writer::id)
        .get()
        .await?;
    let counts = |w: &Writer| (w.articles.len(), w.essays.len());
    assert_eq!(
        writers.iter().map(counts).collect::<Vec<_>>(),
        [(2, 2), (2, 2), (1, 2), (0, 2)]
    );
    let pennames = Penname::query()
        .with(Penname::essays)
        .order_by(Penname::id)
        .get()
        .await?;
    assert_eq!(
        pennames.iter().map(|p| p.essays.len()).collect::<Vec<_>>(),
        [2, 2, 2, 2]
    );

    // RETURNING on a Postgres model.
    let renamed = Article::query()
        .filter(Article::tags.includes("rust"))
        .update_returning(values! { title: "Rusty" })
        .await?;
    assert_eq!(renamed.len(), 2);
    Ok(())
}

#[test]
fn rows_are_replaced_and_indexes_hinted() {
    for (kind, url) in targets("replace-and-hints") {
        run(async {
            let name = format!("replace-and-hints-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                let (id, text) = match db::default_connection()?.kind() {
                    AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT"),
                    AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(100)"),
                    _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
                };
                execute(format!(
                    "DROP TABLE IF EXISTS bs_settings; DROP TABLE IF EXISTS bs_imports; \
                     CREATE TABLE bs_settings (id {id}, name {text} NOT NULL UNIQUE, value {text} NOT NULL, \
                     note {text} NOT NULL DEFAULT 'none'); \
                     CREATE INDEX bs_settings_value_index ON bs_settings (value); \
                     CREATE TABLE bs_imports (name {text} NOT NULL, value {text} NOT NULL)"
                ))
                .await?;
                replace().await?;
                hints().await
            })
            .await;
            let _ = db::query!("DROP TABLE IF EXISTS bs_settings; DROP TABLE IF EXISTS bs_imports")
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

async fn replace() -> Result<()> {
    let dialect = dialect().await?;
    let settings = db::table("bs_settings");
    let first = create!(Setting {
        name: "theme",
        value: "light",
        note: "chosen"
    })
    .await?;
    let second = create!(Setting {
        name: "locale",
        value: "en",
        note: "chosen"
    })
    .await?;

    let replaced = settings
        .insert_or_replace(values! { name: "theme", value: "dark" })
        .await;
    if dialect == Dialect::Postgres {
        assert!(
            matches!(
                replaced,
                Err(Error::Unsupported {
                    what: "INSERT OR REPLACE",
                    dialect: Dialect::Postgres
                })
            ),
            "{replaced:?}"
        );
        let returned = settings
            .insert_or_replace_returning::<(i64,)>(values! { name: "a", value: "b" })
            .await;
        assert!(matches!(returned, Err(Error::Unsupported { .. })), "{returned:?}");
        return settings.truncate().await;
    }
    // MySQL counts the deleted row and the inserted one; SQLite only the inserted one.
    assert_eq!(replaced?, if dialect == Dialect::Sqlite { 1 } else { 2 });

    // The row was deleted and inserted: a new key, and the default for the column not given.
    let theme = Setting::query().filter(Setting::name.eq("theme")).sole().await?;
    assert_ne!(theme.id, first.id);
    assert_eq!((theme.value.as_str(), theme.note.as_str()), ("dark", "none"));

    // One row replaces every row it conflicts with, on any unique index.
    let replaced = settings
        .insert_or_replace(values! { id: second.id, name: "theme", value: "both" })
        .await?;
    assert_eq!(replaced, if dialect == Dialect::Sqlite { 1 } else { 3 });
    let all = Setting::query().get().await?;
    assert_eq!(
        all.iter().map(|s| (s.id, s.value.as_str())).collect::<Vec<_>>(),
        [(second.id, "both")]
    );

    // Nothing to replace inserts; no rows run no query.
    assert_eq!(settings.insert_or_replace(Vec::<db::Values>::new()).await?, 0);

    // From a query.
    db::table("bs_imports")
        .insert([
            values! { name: "theme", value: "imported" },
            values! { name: "size", value: "large" },
        ])
        .await?;
    settings
        .insert_or_replace_using(["name", "value"], db::table("bs_imports").select(["name", "value"]))
        .await?;
    let mut values: Vec<(String, String)> = settings.clone().select(["name", "value"]).get().await?;
    values.sort();
    assert_eq!(
        values,
        [
            ("size".to_owned(), "large".to_owned()),
            ("theme".to_owned(), "imported".to_owned())
        ]
    );

    // Returning the stored rows where the database can: as a type, and as models.
    let returned = settings
        .clone()
        .select(["name", "note"])
        .insert_or_replace_returning::<(String, String)>(values! { name: "size", value: "small" })
        .await;
    let models = Setting::query()
        .insert_or_replace_returning(values! { name: "lang", value: "rust" })
        .await;
    if dialect == Dialect::MySql {
        assert!(
            matches!(returned, Err(Error::Unsupported { what: "RETURNING", .. })),
            "{returned:?}"
        );
        assert!(matches!(models, Err(Error::Unsupported { .. })), "{models:?}");
    } else {
        assert_eq!(returned?, [("size".to_owned(), "none".to_owned())]);
        let models = models?;
        assert_eq!(
            models
                .iter()
                .map(|s| (s.name.as_str(), s.value.as_str()))
                .collect::<Vec<_>>(),
            [("lang", "rust")]
        );
    }
    settings.truncate().await
}

async fn hints() -> Result<()> {
    let dialect = dialect().await?;
    let mysql = matches!(dialect, Dialect::MySql | Dialect::MariaDb);
    for (name, value) in [("theme", "dark"), ("locale", "en"), ("size", "dark")] {
        create!(Setting { name, value, note: "x" }).await?;
    }

    // Reads, counts and models take hints; other databases leave them out.
    let dark = db::table("bs_settings")
        .use_index(["bs_settings_value_index"])
        .filter(col("value").eq("dark"));
    assert_eq!(dark.count().await?, 2);
    assert!(dark.exists().await?);
    let forced = Setting::query()
        .force_index(["bs_settings_value_index"])
        .filter(Setting::value.eq("dark"))
        .order_by(Setting::name)
        .get()
        .await?;
    assert_eq!(
        forced.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["size", "theme"]
    );
    let page = Setting::query()
        .ignore_index(["PRIMARY"])
        .use_index(["bs_settings_value_index"])
        .order_by(Setting::name)
        .paginate(2)
        .await?;
    assert_eq!(page.total(), 3);

    // Updates take them too; deletes leave them out, since MySQL rejects them there.
    let updated = Setting::query()
        .force_index(["bs_settings_value_index"])
        .filter(Setting::value.eq("dark"))
        .update(values! { note: "hinted" })
        .await?;
    assert_eq!(updated, 2);
    let deleted = Setting::query()
        .force_index(["bs_settings_value_index"])
        .filter(Setting::name.eq("size"))
        .delete()
        .await?;
    assert_eq!(deleted, 1);

    // MySQL refuses an index that doesn't exist; elsewhere the hint is left out.
    let missing = db::table("bs_settings").use_index(["bs_settings_nope"]).count().await;
    if mysql {
        assert!(matches!(missing, Err(Error::Database(_))), "{missing:?}");
    } else {
        assert_eq!(missing?, 2);
    }
    db::table("bs_settings").truncate().await
}
