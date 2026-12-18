//! `db::table` queries against real databases.
//!
//! Each scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. Tests share the process-wide registry
//! and the servers' databases, so each uses connection and table names of its own.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use karmaio::stream::{Stream, TryStreamExt};
use samavaya::db::{self, col, exists, sub};
use samavaya::driver::any::AnyPool;
use samavaya::driver::{AssertSqlSafe, raw_sql};
use samavaya::{Error, Result, values};

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Postgres,
    MySql,
    Sqlite,
}

fn targets(test: &str) -> Vec<(Kind, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-table-{test}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut targets = vec![(Kind::Sqlite, format!("sqlite://{}?mode=rwc", path.display()))];
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push((Kind::Postgres, url));
    }
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push((Kind::MySql, url));
    }
    targets
}

/// The tables of one test: `users` and `posts`, named after the test.
#[derive(Clone)]
struct Tables {
    kind: Kind,
    users: String,
    posts: String,
}

impl Tables {
    fn ddl(&self) -> String {
        let (users, posts) = (&self.users, &self.posts);
        let (id, text, json) = match self.kind {
            Kind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT", "JSONB"),
            Kind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(100)", "JSON"),
            Kind::Sqlite => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
        };
        format!(
            "DROP TABLE IF EXISTS {posts}; DROP TABLE IF EXISTS {users}; \
             CREATE TABLE {users} (id {id}, name {text} NOT NULL, email {text} NOT NULL UNIQUE, \
             votes BIGINT NOT NULL DEFAULT 0, score DOUBLE PRECISION, options {json}); \
             CREATE TABLE {posts} (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL)"
        )
    }

    fn users(&self) -> db::Builder {
        db::table(self.users.as_str())
    }

    fn posts(&self) -> db::Builder {
        db::table(self.posts.as_str())
    }

    async fn seed(&self) -> Result<()> {
        self.users()
            .insert([
                values! { name: "Taylor", email: "taylor@example.com", votes: 10, score: 1.5 },
                values! { name: "Abigail", email: "abigail@example.com", votes: 3, score: 2.5 },
                values! { name: "James", email: "james@example.com", votes: 7, score: None::<f64> },
            ])
            .await?;
        let taylor: i64 = self
            .users()
            .filter(col("name").eq("Taylor"))
            .value("id")
            .await?
            .unwrap();
        let james: i64 = self.users().filter(col("name").eq("James")).value("id").await?.unwrap();
        self.posts()
            .insert([
                values! { user_id: taylor, title: "Hello" },
                values! { user_id: taylor, title: "Again" },
                values! { user_id: james, title: "Hi" },
            ])
            .await?;
        Ok(())
    }
}

/// Runs `scenario` once per target, with a connection of its own as the default and fresh tables.
fn each_target(test: &str, scenario: impl AsyncFn(Tables) -> Result<()>) {
    for (kind, url) in targets(test) {
        let name = format!("table-{test}-{kind:?}");
        let tables = Tables {
            kind,
            users: format!("qb_{test}_users"),
            posts: format!("qb_{test}_posts"),
        };

        run(async {
            db::register(&name, AnyPool::connect(&url).await.expect("connect"));
            let conn = db::connection(&name).unwrap();
            raw_sql(AssertSqlSafe(tables.ddl()))
                .execute(&conn)
                .await
                .expect("create tables");

            let result = db::using_connection(&name, scenario(tables.clone())).await;

            raw_sql(AssertSqlSafe(format!(
                "DROP TABLE {}; DROP TABLE {}",
                tables.posts, tables.users
            )))
            .execute(&conn)
            .await
            .expect("drop tables");
            db::unregister(&name).expect("registered").close();

            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

#[test]
fn reads_rows_values_and_aggregates() {
    each_target("reads", async |t| {
        t.seed().await?;
        let users = || t.users().order_by("name");

        let rows: Vec<(String, i64)> = users().select(["name", "votes"]).get().await?;
        assert_eq!(
            rows,
            [("Abigail".into(), 3), ("James".into(), 7), ("Taylor".into(), 10)]
        );

        let first: Option<(String,)> = users().select(["name"]).first().await?;
        assert_eq!(first, Some(("Abigail".into(),)));
        let none: Option<(String,)> = users().select(["name"]).filter(col("votes").gt(100)).first().await?;
        assert_eq!(none, None);

        let sole: (String,) = users().select(["name"]).filter(col("votes").eq(7)).sole().await?;
        assert_eq!(sole.0, "James");
        assert!(matches!(
            users().select(["name"]).sole::<(String,)>().await,
            Err(Error::MultipleRows)
        ));
        assert!(matches!(
            users().filter(col("votes").gt(100)).sole::<(i64,)>().await,
            Err(Error::Database(samavaya::driver::Error::RowNotFound))
        ));

        let id: i64 = users().filter(col("name").eq("James")).value("id").await?.unwrap();
        let found: Option<(String,)> = t.users().select(["name"]).find(id).await?;
        assert_eq!(found, Some(("James".into(),)));

        assert_eq!(users().pluck::<String>("email").await?.len(), 3);
        assert_eq!(users().value::<Option<f64>>("score").await?, Some(Some(2.5)));

        assert_eq!(t.users().count().await?, 3);
        assert_eq!(t.users().filter(col("votes").gt(5)).count().await?, 2);
        assert!(t.users().filter(col("votes").gt(5)).exists().await?);
        assert!(t.users().filter(col("votes").gt(50)).doesnt_exist().await?);

        assert_eq!(t.users().min::<i64>("votes").await?, Some(3));
        assert_eq!(t.users().max::<String>("name").await?, Some("Taylor".into()));
        assert_eq!(t.users().sum::<i64>("votes").await?, Some(20));
        assert_eq!(t.users().sum::<f64>("score").await?, Some(4.0));
        assert_eq!(t.users().avg("votes").await?.map(|a| (a * 100.0).round()), Some(667.0));
        assert_eq!(t.users().filter(col("votes").gt(50)).sum::<i64>("votes").await?, None);

        // Grouped and limited queries aggregate over their rows.
        assert_eq!(t.posts().select(["user_id"]).group_by(["user_id"]).count().await?, 2);
        assert_eq!(users().limit(2).count().await?, 2);
        Ok(())
    });
}

#[test]
fn filters_joins_and_combinations() {
    each_target("filters", async |t| {
        t.seed().await?;
        let names = |q: db::Builder| async move { q.order_by("name").pluck::<String>("name").await };

        assert_eq!(names(t.users().filter(col("name").like("t%"))).await?, ["Taylor"]);
        assert_eq!(names(t.users().filter(col("name").starts_with("ja"))).await?, ["James"]);
        assert_eq!(
            names(t.users().filter(col("name").like_case_sensitive("t%"))).await?,
            [] as [&str; 0]
        );
        assert_eq!(
            names(t.users().filter(col("email").ends_with("@example.com")))
                .await?
                .len(),
            3
        );
        assert_eq!(
            names(t.users().filter(col("name").is_in(["James", "Nobody"]))).await?,
            ["James"]
        );
        assert_eq!(
            names(t.users().filter(col("name").is_in(Vec::<String>::new()))).await?,
            [] as [&str; 0]
        );
        assert_eq!(
            names(t.users().filter(col("votes").between(3, 7))).await?,
            ["Abigail", "James"]
        );
        assert_eq!(names(t.users().filter(col("score").is_null())).await?, ["James"]);
        assert_eq!(
            names(t.users().filter(col("score").is_distinct_from(1.5))).await?,
            ["Abigail", "James"]
        );
        assert_eq!(
            names(
                t.users()
                    .filter(col("votes").gt(5) & !col("name").eq("Taylor") | col("votes").lt(4))
            )
            .await?,
            ["Abigail", "James"]
        );
        assert_eq!(
            names(t.users().filter((col("votes") * 2 + 1).gt(15))).await?,
            ["Taylor"]
        );

        // Subqueries.
        let posters = t.posts().select(["user_id"]);
        assert_eq!(
            names(t.users().filter(col("id").is_in(posters))).await?,
            ["James", "Taylor"]
        );
        let has_posts = exists(
            t.posts()
                .filter(col(&format!("{}.user_id", t.posts)).eq(col(&format!("{}.id", t.users)))),
        );
        assert_eq!(names(t.users().filter(!has_posts)).await?, ["Abigail"]);
        let busy = sub(t.users().filter(col("votes").ge(7)), "busy");
        assert_eq!(
            db::table(busy)
                .order_by("busy.name")
                .pluck::<String>("busy.name")
                .await?,
            ["James", "Taylor"]
        );

        // Joins and grouping.
        let counts: Vec<(String, i64)> = db::table(format!("{} as u", t.users))
            .select((col("u.name"), col("p.id").count().alias("posts")))
            .left_join(format!("{} as p", t.posts), col("p.user_id").eq(col("u.id")))
            .group_by(["u.name"])
            .having(col("p.id").count().ge(1))
            .order_by(col("posts").desc())
            .get()
            .await?;
        assert_eq!(counts, [("Taylor".into(), 2), ("James".into(), 1)]);

        // Ordering, limits and unions.
        assert_eq!(
            t.users()
                .order_by(col("votes").desc())
                .limit(1)
                .offset(1)
                .pluck::<String>("name")
                .await?,
            ["James"]
        );
        let titles = t.posts().select(["title"]);
        let both = titles
            .clone()
            .union(t.users().select(["name as title"]))
            .order_by("title")
            .limit(3);
        assert_eq!(both.pluck::<String>("title").await?, ["Abigail", "Again", "Hello"]);
        assert_eq!(db::union_all([titles.clone(), titles]).count().await?, 6);
        Ok(())
    });
}

#[test]
fn inserts_updates_and_deletes() {
    each_target("writes", async |t| {
        let id = t
            .users()
            .insert_get_id(values! { name: "Taylor", email: "taylor@example.com" }, "id")
            .await?;
        let next = t
            .users()
            .insert_get_id(
                values! { name: "Abigail", email: "abigail@example.com", votes: 2 },
                "id",
            )
            .await?;
        assert_eq!(next, id + 1);
        assert_eq!(t.users().insert(Vec::new()).await?, 0);

        let mismatched = t
            .users()
            .insert([values! { name: "a", email: "a" }, values! { name: "b", votes: 1 }])
            .await;
        assert!(matches!(mismatched, Err(Error::InvalidQuery(_))));

        let taylor = || t.users().filter(col("id").eq(id));
        assert_eq!(taylor().update(values! { votes: 5, name: "Otwell" }).await?, 1);
        assert_eq!(taylor().increment("votes", 2).await?, 1);
        assert_eq!(taylor().decrement("votes", 1).await?, 1);
        assert_eq!(taylor().value::<i64>("votes").await?, Some(6));
        assert_eq!(t.users().update(values! { votes: col("votes") * 10 }).await?, 2);
        assert_eq!(t.users().sum::<i64>("votes").await?, Some(80));

        assert!(matches!(
            t.users().order_by("name").limit(1).update(values! { votes: 0 }).await,
            Err(Error::InvalidQuery(_))
        ));

        assert_eq!(taylor().delete().await?, 1);
        assert_eq!(t.users().count().await?, 1);
        t.users().truncate().await?;
        assert_eq!(t.users().count().await?, 0);
        Ok(())
    });
}

#[test]
fn upserts_and_ignored_duplicates() {
    each_target("upserts", async |t| {
        t.seed().await?;
        let votes = async |email: &'static str| t.users().filter(col("email").eq(email)).value::<i64>("votes").await;

        // An existing email updates `votes`, a new one inserts.
        t.users()
            .upsert(
                [
                    values! { name: "Taylor", email: "taylor@example.com", votes: 99 },
                    values! { name: "Nuno", email: "nuno@example.com", votes: 1 },
                ],
                ["email"],
                ["votes"],
            )
            .await?;
        assert_eq!(votes("taylor@example.com").await?, Some(99));
        assert_eq!(votes("nuno@example.com").await?, Some(1));
        assert_eq!(t.users().count().await?, 4);

        let inserted = t
            .users()
            .insert_or_ignore([
                values! { name: "Dup", email: "taylor@example.com" },
                values! { name: "Mohamed", email: "mohamed@example.com" },
            ])
            .await?;
        assert_eq!(inserted, 1);
        assert_eq!(votes("taylor@example.com").await?, Some(99));

        t.users()
            .update_or_insert(values! { email: "james@example.com" }, values! { votes: 70 })
            .await?;
        t.users()
            .update_or_insert(
                values! { email: "dries@example.com" },
                values! { name: "Dries", votes: 4 },
            )
            .await?;
        assert_eq!(votes("james@example.com").await?, Some(70));
        assert_eq!(votes("dries@example.com").await?, Some(4));
        assert_eq!(t.users().count().await?, 6);
        Ok(())
    });
}

#[test]
fn json_columns() {
    each_target("json", async |t| {
        let options = serde_json::json!({ "theme": "dark", "size": 3 });
        t.users()
            .insert([
                values! { name: "Ada", email: "ada@example.com", options: options },
                values! { name: "Bo", email: "bo@example.com", options: serde_json::json!({ "theme": "light" }) },
            ])
            .await?;

        let dark = t.users().filter(col("options->theme").eq("dark"));
        assert_eq!(dark.pluck::<String>("name").await?, ["Ada"]);
        assert_eq!(t.users().filter(col("options->size").json_has_key()).count().await?, 1);

        t.users()
            .filter(col("name").eq("Bo"))
            .update(values! { "options->theme": "dark" })
            .await?;
        assert_eq!(dark.count().await?, 2);
        Ok(())
    });
}

#[test]
fn streams_and_chunks() {
    each_target("streams", async |t| {
        let rows: Vec<_> = (1..=7)
            .map(|n| values! { name: format!("user {n}"), email: format!("{n}@example.com"), votes: n })
            .collect();
        t.users().insert(rows).await?;
        let by_votes = || t.users().select(["id", "votes"]).order_by("votes");

        let all: Vec<(i64, i64)> = by_votes().cursor::<(i64, i64)>().try_collect().await?;
        assert_eq!(all.iter().map(|r| r.1).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7]);

        let pages: Vec<Vec<(i64, i64)>> = by_votes()
            .offset(1)
            .limit(5)
            .chunk::<(i64, i64)>(2)
            .try_collect()
            .await?;
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        assert_eq!(pages[0][0].1, 2);

        let unordered = t.users().chunk::<(i64,)>(2).try_collect::<Vec<_>>().await;
        assert!(matches!(unordered, Err(Error::InvalidQuery(_))));

        // Deleting the rows being read doesn't skip any.
        let mut seen = Vec::new();
        let mut pages = t.users().select(["id", "votes"]).chunk_by_id::<(i64, i64)>(3, "id");
        while let Some(page) = pages.next().await.transpose()? {
            let ids: Vec<i64> = page.iter().map(|r| r.0).collect();
            seen.extend(page.iter().map(|r| r.1));
            t.users().filter(col("id").is_in(ids)).delete().await?;
        }
        assert_eq!(seen, [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(t.users().count().await?, 0);

        let rows: Vec<_> = (1..=5)
            .map(|n| values! { name: format!("again {n}"), email: format!("again{n}@example.com"), votes: n })
            .collect();
        t.users().insert(rows).await?;
        let votes = || t.users().select(["id", "votes"]);

        let pages: Vec<Vec<(i64, i64)>> = votes().chunk_by_id_desc(2, "id").try_collect().await?;
        assert_eq!(
            pages
                .iter()
                .map(|p| p.iter().map(|r| r.1).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            [vec![5, 4], vec![3, 2], vec![1]]
        );

        // One row at a time, a page per query; deleting the row just read skips none.
        let mut seen = Vec::new();
        let mut rows = votes().lazy_by_id::<(i64, i64)>(2, "id");
        while let Some((id, votes)) = rows.next().await.transpose()? {
            seen.push(votes);
            t.users().filter(col("id").eq(id)).delete().await?;
        }
        assert_eq!(seen, [1, 2, 3, 4, 5]);

        t.users()
            .insert([
                values! { name: "a", email: "a@example.com", votes: 1 },
                values! { name: "b", email: "b@example.com", votes: 2 },
            ])
            .await?;
        let down: Vec<(i64, i64)> = votes().lazy_by_id_desc::<(i64, i64)>(1, "id").try_collect().await?;
        assert_eq!(down.iter().map(|r| r.1).collect::<Vec<_>>(), [2, 1]);
        assert!(matches!(
            votes().lazy_by_id::<(i64, i64)>(0, "id").try_collect::<Vec<_>>().await,
            Err(Error::InvalidQuery(_))
        ));
        Ok(())
    });
}

#[test]
fn optional_filters_custom_orders_and_inserts_from_queries() {
    each_target("conveniences", async |t| {
        t.seed().await?;
        let names = |q: db::Builder| async move { q.pluck::<String>("name").await };

        // A `None` filter adds nothing; a `Some` one filters.
        let (none, some): (Option<i64>, Option<i64>) = (None, Some(7));
        assert_eq!(t.users().filter(col("votes").eq_if_some(none)).count().await?, 3);
        assert_eq!(names(t.users().filter(col("votes").eq_if_some(some))).await?, ["James"]);
        let search: Option<String> = Some("AYL".into());
        assert_eq!(
            names(t.users().filter(col("name").contains_if_some(&search))).await?,
            ["Taylor"]
        );
        assert_eq!(
            t.users()
                .filter(col("name").contains_if_some(None::<&str>))
                .to_sql(samavaya::Dialect::Postgres)?,
            format!(r#"SELECT * FROM "{}""#, t.users)
        );

        // Listed values first, in the list's order, then the rest.
        assert_eq!(
            names(t.users().in_order_of("name", ["James", "Taylor"])).await?,
            ["James", "Taylor", "Abigail"]
        );
        assert_eq!(
            names(t.users().in_order_of("votes", [3_i64, 10, 7])).await?,
            ["Abigail", "Taylor", "James"]
        );
        assert_eq!(
            names(t.users().in_order_of("name", Vec::<&str>::new()).order_by("name")).await?,
            ["Abigail", "James", "Taylor"]
        );
        // `NULL` takes the place of `None`.
        assert_eq!(
            names(t.users().in_order_of("score", [None, Some(2.5)])).await?[..2],
            ["James", "Abigail"]
        );

        // Insert the rows of a query.
        let inserted = t
            .posts()
            .insert_using(
                ["user_id", "title"],
                t.users().select(["id", "name"]).filter(col("votes").gt(5)),
            )
            .await?;
        assert_eq!(inserted, 2);
        let copied: Vec<String> = t
            .posts()
            .filter(col("title").is_in(["James", "Taylor"]))
            .order_by("title")
            .pluck("title")
            .await?;
        assert_eq!(copied, ["James", "Taylor"]);
        assert!(matches!(
            t.posts()
                .insert_using([col("title").lower()], t.users().select(["name"]))
                .await,
            Err(Error::InvalidQuery(_))
        ));
        Ok(())
    });
}

#[test]
fn queries_join_transactions_and_pick_targets() {
    each_target("targets", async |t| {
        t.seed().await?;
        let name = db::default_connection()?.name().to_owned();

        // Ambient queries join the transaction, and roll back with it.
        let result: Result<()> = db::transaction(async |tx| {
            t.users().filter(col("name").eq("Taylor")).delete().await?;
            assert_eq!(t.users().count().await?, 2);
            assert_eq!(tx.table(t.users.as_str()).count().await?, 2);
            assert_eq!(t.users().on(&mut *tx).count().await?, 2);

            // Outside it, through the pool.
            assert_eq!(t.users().on(db::connection(&name)?.pool()).count().await?, 3);
            Err(Error::other("roll back"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(t.users().count().await?, 3);

        // A query given a transaction fails once it has finished.
        let tx = db::begin().await?;
        let query = t.users().on(&tx);
        assert_eq!(query.count().await?, 3);
        tx.commit().await?;
        assert!(matches!(query.count().await, Err(Error::TransactionFinished)));

        // A named connection and a connection handle.
        assert_eq!(t.users().connection(&name).count().await?, 3);
        assert_eq!(db::connection(&name)?.table(t.users.as_str()).count().await?, 3);
        assert!(matches!(
            t.users().connection("table-missing").count().await,
            Err(Error::UnknownConnection(_))
        ));

        // A stream holds the transaction's connection.
        db::transaction(async |_| {
            let mut rows = t.users().select(["id"]).cursor::<(i64,)>();
            assert!(rows.next().await.is_some());
            let busy = t.users().count().await.unwrap_err();
            assert!(busy.to_string().contains("busy"), "{busy}");
            drop(rows);
            assert_eq!(t.users().count().await?, 3);
            Ok(())
        })
        .await?;
        Ok(())
    });
}

#[test]
fn narrowed_queries_run_on_their_backend() {
    use samavaya::driver::mysql::MySql;
    use samavaya::driver::postgres::Postgres;
    use samavaya::driver::sqlite::Sqlite;

    each_target("narrow", async |t| {
        t.seed().await?;
        let base = t.users().filter(col("votes").gt(5));

        let count = match t.kind {
            Kind::Postgres => base.clone().narrow::<Postgres>().count().await?,
            Kind::MySql => base.clone().narrow::<MySql>().count().await?,
            Kind::Sqlite => base.clone().narrow::<Sqlite>().count().await?,
        };
        assert_eq!(count, 2);

        let wrong = match t.kind {
            Kind::Postgres => base.narrow::<Sqlite>().count().await,
            Kind::MySql | Kind::Sqlite => base.narrow::<Postgres>().count().await,
        };
        assert!(matches!(wrong, Err(Error::WrongBackend { .. })), "{wrong:?}");
        Ok(())
    });
}

/// Builder and transaction futures stay small, so handlers that await several queries don't
/// overflow a thread's stack in debug builds: inline, the driver's futures made each one about
/// 17 KB, and a transaction around one twice that.
#[test]
fn futures_stay_small() {
    let query = db::table("t").filter(col("a").eq(1));
    for (what, size) in [
        ("count", size_of_val(&query.count())),
        ("get", size_of_val(&query.get::<(i64,)>())),
        ("update", size_of_val(&query.update(values! { a: 1 }))),
        (
            "insert_get_id",
            size_of_val(&query.insert_get_id(values! { a: 1 }, "id")),
        ),
        (
            "transaction",
            size_of_val(&db::transaction(async |_| query.count().await.map(drop))),
        ),
    ] {
        assert!(size < 8 * 1024, "{what}: {size} bytes");
    }
}
