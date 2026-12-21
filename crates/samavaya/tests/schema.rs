//! The schema builder against real databases.
//!
//! Each scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. Tests share the process-wide registry
//! and the servers' databases, so each uses connection and table names of its own.

#![cfg(all(
    feature = "schema",
    feature = "postgres",
    feature = "mysql",
    feature = "_sqlite",
    feature = "json",
    feature = "jiff",
    feature = "uuid"
))]

use samavaya::db::{self, col};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::Uuid;
use samavaya::driver::types::jiff::Timestamp;
use samavaya::driver::types::jiff::civil::{Date, DateTime, Time, date, time};
use samavaya::driver::types::jiff::tz::Offset;
use samavaya::schema::{self, Algorithm, AlterLock, ForeignAction};
use samavaya::{Error, Result, values};

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets(test: &str) -> Vec<(AnyKind, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-schema-{test}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut targets = vec![(AnyKind::Sqlite, format!("sqlite://{}?mode=rwc", path.display()))];
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push((AnyKind::Postgres, url));
    }
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push((AnyKind::MySql, url));
    }
    targets
}

/// Runs `scenario` once per target, with a connection of its own as the default, then drops
/// the tables named `tables`, children first.
fn each_target(test: &str, tables: &[&str], scenario: impl AsyncFn(AnyKind) -> Result<()>) {
    for (kind, url) in targets(test) {
        let name = format!("schema-{test}-{kind:?}");
        run(async {
            db::register(&name, AnyPool::connect(&url).await.expect("connect"));
            let drop = async || {
                for table in tables {
                    schema::drop_if_exists(table).await.expect("drop");
                }
            };
            db::using_connection(&name, drop()).await;

            let result = db::using_connection(&name, scenario(kind)).await;

            db::using_connection(&name, drop()).await;
            db::unregister(&name).expect("registered").close();
            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

async fn create_users(users: &str) -> Result<()> {
    schema::create(users, |t| {
        t.id();
        t.string("email").unique();
        t.string("name").length(100);
        t.integer("votes").default(0);
        t.boolean("active").default(true);
        t.timestamps();
    })
    .await
}

async fn create_posts(posts: &str, users: &str) -> Result<()> {
    schema::create(posts, |t| {
        t.id();
        t.foreign_id("user_id").constrained_on(users).cascade_on_delete();
        t.string("title");
        t.json("meta").nullable();
        t.index(["user_id", "title"]);
    })
    .await
}

#[test]
fn creates_and_inspects_tables() {
    let (users, posts) = ("sb_inspect_users", "sb_inspect_posts");
    each_target("inspect", &[posts, users], async |kind| {
        create_users(users).await?;
        create_posts(posts, users).await?;

        assert!(schema::has_table(users).await?);
        assert!(!schema::has_table("sb_inspect_missing").await?);
        let tables = schema::tables().await?;
        assert!(tables.iter().any(|t| t == users) && tables.iter().any(|t| t == posts));
        assert!(schema::has_column(users, "EMAIL").await?);
        assert!(schema::has_columns(users, ["id", "votes"]).await?);
        assert!(!schema::has_columns(users, ["id", "missing"]).await?);
        assert_eq!(
            schema::column_names(users).await?,
            ["id", "email", "name", "votes", "active", "created_at", "updated_at"]
        );

        let columns = schema::columns(users).await?;
        let column = |name: &str| columns.iter().find(|c| c.name == name).unwrap();
        assert!(column("id").auto_increment && !column("id").nullable);
        assert!(!column("email").auto_increment && !column("email").nullable);
        assert!(column("created_at").nullable);
        assert!(column("name").full_type.contains("100"), "{:?}", column("name"));
        assert!(column("votes").default.as_deref().unwrap_or_default().contains('0'));
        assert!(schema::columns("sb_inspect_missing").await?.is_empty());

        let indexes = schema::indexes(users).await?;
        assert!(indexes.iter().any(|i| i.primary && i.columns == ["id"]), "{indexes:?}");
        let email = indexes
            .iter()
            .find(|i| i.name == format!("{users}_email_unique"))
            .unwrap();
        assert!(email.unique && !email.primary && email.columns == ["email"]);
        assert!(schema::has_index(posts, ["user_id", "title"]).await?);
        assert!(schema::has_index(posts, format!("{posts}_user_id_title_index")).await?);
        assert!(!schema::has_index(posts, ["title"]).await?);

        let keys = schema::foreign_keys(posts).await?;
        assert_eq!(keys.len(), 1);
        let key = &keys[0];
        assert_eq!(key.name.as_deref(), Some(format!("{posts}_user_id_foreign").as_str()));
        assert_eq!(
            (key.columns.as_slice(), key.foreign_table.as_str()),
            (&["user_id".to_owned()][..], users)
        );
        assert_eq!(key.foreign_columns, ["id"]);
        assert_eq!(key.on_delete, ForeignAction::Cascade);
        // MariaDB reports the default as `RESTRICT`, which InnoDB treats as `NO ACTION`.
        assert!(matches!(
            key.on_update,
            ForeignAction::NoAction | ForeignAction::Restrict
        ));
        assert_eq!(key.foreign_schema.is_some(), kind != AnyKind::Sqlite);

        // The keys work: defaults apply, and deleting a user deletes their posts.
        db::table(users)
            .insert(values! { email: "ada@example.com", name: "Ada" })
            .await?;
        let (id, votes, active): (i64, i32, bool) = db::table(users)
            .select(["id", "votes", "active"])
            .first()
            .await?
            .unwrap();
        assert_eq!((votes, active), (0, true));
        db::table(posts).insert(values! { user_id: id, title: "Hi" }).await?;
        let orphan = db::table(posts)
            .insert(values! { user_id: id + 100, title: "Lost" })
            .await;
        assert!(orphan.is_err(), "the foreign key refuses a missing user");
        db::table(users).filter(col("id").eq(id)).delete().await?;
        assert_eq!(db::table(posts).count().await?, 0);
        Ok(())
    });
}

#[test]
fn column_types_decode_the_same_everywhere() {
    let table = "sb_types";
    each_target("types", &[table], async |_| {
        schema::create(table, |t| {
            t.tiny_integer("tiny");
            t.small_integer("small");
            t.medium_integer("medium");
            t.integer("int");
            t.big_integer("big");
            t.float("float");
            t.double("double");
            t.boolean("flag");
            t.string("string");
            t.char("code").length(3);
            t.text("text");
            t.long_text("long");
            t.enumeration("status", ["draft", "live"]);
            t.binary("bytes");
            t.date("date");
            t.time("time");
            t.date_time("local");
            t.timestamp("at");
            t.json("json");
            t.uuid("uuid");
            t.timestamp("defaulted").use_current();
        })
        .await?;

        let date = date(2026, 12, 10);
        let time = time(12, 30, 15, 250_000_000);
        let local = date.to_datetime(time);
        let at: Timestamp = Offset::UTC.to_timestamp(local).unwrap();
        let uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
        let json = serde_json::json!({ "a": [1, 2] });
        db::table(table)
            .insert(values! {
                tiny: 7_i16, small: -300_i16, medium: 70_000_i32, int: 2_000_000_000_i32,
                big: 9_000_000_000_i64, float: 1.5_f32, double: 2.25_f64, flag: true,
                string: "s", code: "abc", text: "t", long: "l", status: "live",
                bytes: vec![0_u8, 1, 255], date: date, time: time, local: local, at: at,
                json: json.clone(), uuid: uuid,
            })
            .await?;

        let numbers: (i16, i16, i32, i32, i64, f32, f64, bool) = db::table(table)
            .select(["tiny", "small", "medium", "int", "big", "float", "double", "flag"])
            .first()
            .await?
            .unwrap();
        assert_eq!(
            numbers,
            (7, -300, 70_000, 2_000_000_000, 9_000_000_000, 1.5, 2.25, true)
        );

        let texts: (String, String, String, String, String, Vec<u8>) = db::table(table)
            .select(["string", "code", "text", "long", "status", "bytes"])
            .first()
            .await?
            .unwrap();
        assert_eq!(
            texts,
            (
                "s".into(),
                "abc".into(),
                "t".into(),
                "l".into(),
                "live".into(),
                vec![0, 1, 255]
            )
        );

        let times: (Date, Time, DateTime, Timestamp, serde_json::Value, Uuid, Timestamp) = db::table(table)
            .select(["date", "time", "local", "at", "json", "uuid", "defaulted"])
            .first()
            .await?
            .unwrap();
        assert_eq!((times.0, times.1, times.2, times.3), (date, time, local, at));
        assert_eq!((&times.4, times.5), (&json, uuid));
        assert!(
            Timestamp::now().duration_since(times.6).as_secs().abs() < 3600,
            "defaulted to now: {}",
            times.6
        );

        // The enum refuses other values.
        let bad = db::table(table)
            .insert(values! {
                tiny: 1_i16, small: 1_i16, medium: 1_i32, int: 1_i32, big: 1_i64, float: 1_f32, double: 1_f64,
                flag: false, string: "s", code: "abc", text: "t", long: "l", status: "gone",
                bytes: vec![0_u8], date: date, time: time, local: local, at: at, json: json, uuid: uuid,
            })
            .await;
        assert!(bad.is_err(), "an enum column refuses other values");
        Ok(())
    });
}

#[test]
fn alters_tables_and_keeps_their_rows() {
    let (users, posts) = ("sb_alter_users", "sb_alter_posts");
    each_target("alter", &[posts, users], async |_| {
        create_users(users).await?;
        create_posts(posts, users).await?;
        db::table(users)
            .insert([
                values! { email: "ada@example.com", name: "Ada", votes: 3 },
                values! { email: "bo@example.com", name: "Bo", votes: 5 },
            ])
            .await?;
        let ada: i64 = db::table(users)
            .filter(col("name").eq("Ada"))
            .value("id")
            .await?
            .unwrap();
        db::table(posts)
            .insert(values! { user_id: ada, title: "Hello" })
            .await?;

        // Added columns, with and without defaults.
        schema::table(users, |t| {
            t.string("nickname").nullable().unique();
            t.integer("level").default(1).index();
            t.timestamp("seen_at").nullable();
        })
        .await?;
        let levels: Vec<i32> = db::table(users).order_by("id").pluck("level").await?;
        assert_eq!(levels, [1, 1]);
        assert!(schema::has_index(users, ["nickname"]).await?);

        // A changed column: wider, nullable, with a default. SQLite recreates the table.
        schema::table(users, |t| {
            t.string("name").length(200).nullable().default("anonymous").change();
            t.big_integer("votes").default(0).change();
        })
        .await?;
        let columns = schema::columns(users).await?;
        let name = columns.iter().find(|c| c.name == "name").unwrap();
        assert!(name.nullable && name.full_type.contains("200"), "{name:?}");
        db::table(users).insert(values! { email: "cy@example.com" }).await?;
        let names: Vec<(String, i64)> = db::table(users).order_by("id").select(["name", "votes"]).get().await?;
        assert_eq!(
            names,
            [("Ada".into(), 3), ("Bo".into(), 5), ("anonymous".into(), 0)],
            "rows and the key sequence survive"
        );
        // Indexes and keys survive too.
        assert!(schema::has_index(users, ["email"]).await? && schema::has_index(users, ["level"]).await?);
        assert!(
            schema::indexes(users)
                .await?
                .iter()
                .any(|i| i.primary && i.columns == ["id"])
        );
        assert_eq!(
            db::table(posts).count().await?,
            1,
            "recreating a table keeps its children's rows"
        );

        // Renamed and dropped columns, and an index on a dropped column.
        schema::table(users, |t| {
            t.rename_column("nickname", "handle");
            t.drop_column(["level", "seen_at"]);
        })
        .await?;
        assert!(schema::has_column(users, "handle").await?);
        assert!(!schema::has_columns(users, ["level"]).await? && !schema::has_column(users, "seen_at").await?);
        assert!(!schema::has_index(users, ["level"]).await?);

        // Indexes: renamed, then dropped.
        schema::table(users, |t| {
            t.index("handle").name("users_handle_lookup");
        })
        .await?;
        schema::table(users, |t| t.rename_index("users_handle_lookup", "users_handle_find")).await?;
        assert!(schema::has_index(users, "users_handle_find").await?);
        schema::table(users, |t| {
            t.drop_index("users_handle_find");
            t.drop_unique(["email"]);
        })
        .await?;
        assert!(!schema::has_index(users, "users_handle_find").await?);
        assert!(!schema::has_index(users, ["email"]).await?);

        // Foreign keys: dropped by columns, added back with another action.
        schema::table(posts, |t| t.drop_foreign(["user_id"])).await?;
        assert!(schema::foreign_keys(posts).await?.is_empty());
        schema::table(posts, |t| {
            t.foreign("user_id").on(users).restrict_on_delete();
        })
        .await?;
        let keys = schema::foreign_keys(posts).await?;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].on_delete, ForeignAction::Restrict);
        assert!(db::table(users).filter(col("id").eq(ada)).delete().await.is_err());

        // A foreign key column, dropped with its key.
        schema::table(posts, |t| t.drop_constrained_foreign_id("user_id")).await?;
        assert!(!schema::has_column(posts, "user_id").await?);
        assert!(schema::foreign_keys(posts).await?.is_empty());
        Ok(())
    });
}

#[test]
fn renames_and_drops_tables() {
    let (from, to) = ("sb_rename_from", "sb_rename_to");
    each_target("rename", &[from, to], async |_| {
        schema::create(from, |t| {
            t.integer("a");
            t.integer("b");
            t.primary("a");
        })
        .await?;
        let primary = async |table| {
            let indexes = schema::indexes(table).await?;
            Ok::<_, Error>(indexes.into_iter().find(|i| i.primary).map(|i| i.columns))
        };
        assert_eq!(primary(from).await?, Some(vec!["a".to_owned()]));

        // The primary key, replaced.
        schema::table(from, |t| {
            t.drop_primary();
            t.primary(["a", "b"]);
        })
        .await?;
        assert_eq!(primary(from).await?, Some(vec!["a".to_owned(), "b".to_owned()]));

        schema::rename(from, to).await?;
        assert!(!schema::has_table(from).await? && schema::has_table(to).await?);
        schema::drop(to).await?;
        assert!(!schema::has_table(to).await?);
        assert!(schema::drop(to).await.is_err());
        schema::drop_if_exists(to).await?;
        Ok(())
    });
}

#[test]
fn runs_in_transactions_and_on_explicit_targets() {
    let (users, posts) = ("sb_tx_users", "sb_tx_posts");
    each_target("tx", &[posts, users], async |kind| {
        let conn = db::default_connection()?;
        create_users(users).await?;
        conn.schema()
            .table(users, |t| {
                t.string("bio").nullable();
            })
            .await?;
        assert!(conn.schema().has_column(users, "bio").await?);

        // Postgres and SQLite roll schema changes back with the transaction.
        let result = db::transaction(async |tx| {
            tx.schema()
                .table(users, |t| {
                    t.string("motto").nullable();
                })
                .await?;
            Err::<(), _>(Error::InvalidQuery("roll back"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(schema::has_column(users, "motto").await?, kind == AnyKind::MySql);

        // SQLite can't recreate a table other tables reference inside a transaction.
        create_posts(posts, users).await?;
        let change = db::transaction(async |_| {
            schema::table(users, |t| {
                t.text("bio").nullable().change();
            })
            .await
        })
        .await;
        match kind {
            AnyKind::Sqlite => assert!(matches!(change, Err(Error::Schema(_))), "{change:?}"),
            _ => change?,
        }
        Ok(())
    });
}

#[test]
fn sqlite_rebuilds_keep_checks_generated_columns_and_triggers() {
    use samavaya::driver::{AssertSqlSafe, raw_sql};

    let (items, log) = ("sb_rebuild_items", "sb_rebuild_log");
    each_target("rebuild", &[items, log], async |kind| {
        if kind != AnyKind::Sqlite {
            return Ok(());
        }
        let conn = db::default_connection()?;
        raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {log} (note TEXT); \
             CREATE TABLE {items} (id INTEGER PRIMARY KEY, price INTEGER NOT NULL CHECK (price >= 0), \
             qty INTEGER NOT NULL DEFAULT 1, total INTEGER GENERATED ALWAYS AS (price * qty) VIRTUAL, \
             note TEXT COLLATE NOCASE, CONSTRAINT positive_qty CHECK (qty > 0)); \
             CREATE TRIGGER {items}_logged AFTER INSERT ON {items} BEGIN INSERT INTO {log} VALUES ('added'); END"
        )))
        .execute(&conn)
        .await?;
        db::table(items).insert(values! { price: 5, qty: 2, note: "a" }).await?;

        schema::table(items, |t| {
            t.text("note").nullable().change();
            t.string("label").default("none");
        })
        .await?;

        let total: Option<i64> = db::table(items).value("total").await?;
        assert_eq!(total, Some(10), "the generated column is kept");
        assert!(
            db::table(items).insert(values! { price: -1 }).await.is_err(),
            "the column check is kept"
        );
        assert!(
            db::table(items).insert(values! { price: 1, qty: 0 }).await.is_err(),
            "the table check is kept"
        );
        db::table(items).insert(values! { price: 1 }).await?;
        assert_eq!(db::table(log).count().await?, 2, "the trigger is kept");
        let label: Option<String> = db::table(items).value("label").await?;
        assert_eq!(label.as_deref(), Some("none"));
        Ok(())
    });
}

#[test]
fn generated_columns_checks_and_large_table_options() {
    let items = "sb_generated_items";
    each_target("generated", &[items], async |kind| {
        schema::create(items, |t| {
            t.id();
            t.integer("price");
            t.integer("quantity");
            t.big_integer("total").stored_as("price * quantity");
            t.integer("doubled").nullable().virtual_as("price * 2");
            t.check("sb_generated_price_positive", "price >= 0");
        })
        .await?;
        db::table(items).insert(values! { price: 3, quantity: 4 }).await?;
        let computed: Vec<(i64, Option<i32>)> = db::table(items).select(["total", "doubled"]).get().await?;
        assert_eq!(computed, [(12, Some(6))]);
        assert!(
            db::table(items)
                .insert(values! { price: -1, quantity: 1 })
                .await
                .is_err(),
            "the check holds"
        );

        let columns = schema::columns(items).await?;
        let total = columns.iter().find(|c| c.name == "total").unwrap();
        let generated = total.generated.as_ref().expect("total is generated");
        assert!(
            generated.stored && generated.expression.contains("quantity"),
            "{total:?}"
        );
        assert_eq!(total.default, None);
        let doubled = columns.iter().find(|c| c.name == "doubled").unwrap();
        assert!(
            !doubled.generated.as_ref().expect("doubled is generated").stored,
            "{doubled:?}"
        );
        assert!(columns.iter().find(|c| c.name == "price").unwrap().generated.is_none());

        // Checks are added and dropped by name; SQLite recreates the table, keeping the rows.
        schema::table(items, |t| {
            t.check("sb_generated_quantity_positive", "quantity > 0");
            t.drop_check("sb_generated_price_positive");
        })
        .await?;
        db::table(items).insert(values! { price: -1, quantity: 1 }).await?;
        assert!(
            db::table(items)
                .insert(values! { price: 1, quantity: 0 })
                .await
                .is_err(),
            "the new check holds"
        );
        let totals: Vec<i64> = db::table(items).order_by("id").pluck("total").await?;
        assert_eq!(totals, [12, -1], "the generated column survives");
        assert!(
            schema::table(items, |t| t.drop_check("sb_generated_missing"))
                .await
                .is_err(),
            "dropping a missing check fails"
        );

        // Indexes built without blocking writes, as each database allows.
        schema::table(items, |t| {
            t.index("quantity").concurrently();
            t.unique(["price", "quantity"]).concurrently();
            t.algorithm(Algorithm::Inplace);
            t.lock(AlterLock::None);
        })
        .await?;
        assert!(schema::has_index(items, ["quantity"]).await?);
        assert!(schema::has_index(items, ["price", "quantity"]).await?);
        assert!(
            db::table(items)
                .insert(values! { price: 3, quantity: 4 })
                .await
                .is_err(),
            "the concurrently built unique key holds"
        );
        if kind == AnyKind::MySql {
            // MySQL refuses what can't be done as asked.
            assert!(
                schema::table(items, |t| {
                    t.index("price");
                    t.algorithm(Algorithm::Instant);
                })
                .await
                .is_err(),
                "an index can't be built instantly"
            );
        }
        Ok(())
    });
}

#[test]
fn table_options_placement_and_starting_values() {
    let (logs, tickets, people) = ("sb_options_logs", "sb_options_tickets", "sb_options_people");
    each_target("options", &[logs, tickets, people], async |kind| {
        schema::create(logs, |t| {
            t.id().starting_value(1000);
            t.string("message");
            t.engine("InnoDB");
            t.charset("utf8mb4");
            t.collation("utf8mb4_bin");
            t.comment("Audit log's entries");
        })
        .await?;
        db::table(logs).insert(values! { message: "first" }).await?;
        let id: i64 = db::table(logs).value("id").await?.expect("a row");
        assert_eq!(id, 1000);

        let comment = |table: &'static str| async move {
            let (comment,): (Option<String>,) = match kind {
                AnyKind::Postgres => {
                    db::query!("SELECT obj_description({table}::regclass) AS c")
                        .sole()
                        .await?
                }
                AnyKind::MySql => {
                    db::query!(
                        "SELECT table_comment AS c FROM information_schema.tables \
                         WHERE table_schema = DATABASE() AND table_name = {table}"
                    )
                    .sole()
                    .await?
                }
                _ => (None,),
            };
            Ok::<_, Error>(comment)
        };
        match kind {
            AnyKind::Sqlite => assert_eq!(comment(logs).await?, None),
            _ => assert_eq!(comment(logs).await?.as_deref(), Some("Audit log's entries")),
        }
        if kind == AnyKind::MySql {
            let (engine, collation): (String, String) = db::query!(
                "SELECT engine, table_collation FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_name = {logs}"
            )
            .sole()
            .await?;
            assert_eq!((engine.as_str(), collation.as_str()), ("InnoDB", "utf8mb4_bin"));
        }

        // A comment can change later; table options can't.
        schema::table(logs, |t| t.comment("Entries")).await?;
        if kind != AnyKind::Sqlite {
            assert_eq!(comment(logs).await?.as_deref(), Some("Entries"));
        }
        assert!(matches!(
            schema::table(logs, |t| t.engine("MyISAM")).await,
            Err(Error::InvalidQuery(_))
        ));

        // Auto-incrementing columns added later start where asked.
        schema::create(tickets, |t| {
            t.string("title");
        })
        .await?;
        schema::table(tickets, |t| {
            t.increments("number").starting_value(500);
        })
        .await?;
        db::table(tickets).insert(values! { title: "a" }).await?;
        db::table(tickets).insert(values! { title: "b" }).await?;
        let numbers: Vec<i32> = db::table(tickets).order_by("number").pluck("number").await?;
        assert_eq!(numbers, [500, 501]);

        // Columns are placed where asked on MySQL, and added at the end elsewhere.
        schema::create(people, |t| {
            t.id();
            t.string("email");
            t.string("password");
        })
        .await?;
        schema::table(people, |t| {
            t.after("email", |t| {
                t.string("line1").nullable();
                t.string("line2").nullable();
            });
            t.string("nickname").nullable().first();
        })
        .await?;
        let names = schema::column_names(people).await?;
        if kind == AnyKind::MySql {
            assert_eq!(names, ["nickname", "id", "email", "line1", "line2", "password"]);
        } else {
            assert_eq!(names, ["id", "email", "password", "line1", "line2", "nickname"]);
        }
        Ok(())
    });
}

#[test]
fn temporary_tables_live_in_their_session() {
    let scratch = "sb_temporary_scratch";
    each_target("temporary", &[], async |_| {
        let rows = db::transaction(async |tx| {
            tx.schema()
                .create(scratch, |t| {
                    t.temporary();
                    t.id().starting_value(10);
                    t.string("name");
                })
                .await?;
            db::table(scratch).insert(values! { name: "a" }).await?;
            let ids: Vec<i64> = db::table(scratch).pluck("id").await?;
            tx.schema().drop(scratch).await?;
            Ok::<_, Error>(ids)
        })
        .await?;
        assert_eq!(rows, [10]);
        assert!(!schema::has_table(scratch).await?);
        Ok(())
    });
}

#[test]
fn collations_charsets_and_index_methods() {
    let codes = "sb_collation_codes";
    each_target("collation", &[codes], async |kind| {
        let collation = match kind {
            AnyKind::Postgres => "C",
            AnyKind::MySql => "utf8mb4_bin",
            _ => "NOCASE",
        };
        schema::create(codes, |t| {
            t.id();
            t.string("code").collation(collation);
            t.string("legacy").charset("latin1").nullable();
            t.string("born").nullable();
            t.json("meta").nullable();
        })
        .await?;
        db::table(codes)
            .insert([values! { code: "a" }, values! { code: "B" }])
            .await?;
        let ordered: Vec<String> = db::table(codes).order_by("code").pluck("code").await?;
        let matched = db::table(codes).filter(col("code").eq("A")).count().await?;
        if kind == AnyKind::Sqlite {
            assert_eq!((ordered, matched), (vec!["a".to_owned(), "B".to_owned()], 1));
        } else {
            assert_eq!((ordered, matched), (vec!["B".to_owned(), "a".to_owned()], 0));
        }

        let reported = async |column: &str| {
            let columns = schema::columns(codes).await?;
            Ok::<_, Error>(columns.into_iter().find(|c| c.name == column).unwrap().collation)
        };
        assert_eq!(reported("code").await?.as_deref(), Some(collation));
        match kind {
            AnyKind::MySql => {
                let legacy = reported("legacy").await?.unwrap_or_default();
                assert!(legacy.starts_with("latin1"), "{legacy}");
            }
            _ => assert_eq!(reported("legacy").await?, None),
        }

        // A change elsewhere keeps the collation, also when SQLite recreates the table.
        schema::table(codes, |t| {
            t.string("legacy").length(50).nullable().change();
        })
        .await?;
        assert_eq!(reported("code").await?.as_deref(), Some(collation));

        // Index methods, as each server names them; SQLite ignores them.
        let method = if kind == AnyKind::Postgres { "gin" } else { "hash" };
        let column = if kind == AnyKind::Postgres { "meta" } else { "code" };
        schema::table(codes, |t| {
            t.index(column).using(method);
        })
        .await?;
        assert!(schema::has_index(codes, [column]).await?);

        if kind == AnyKind::Postgres {
            // `using` converts what a plain cast can't.
            db::table(codes).update(values! { born: "02/01/2024" }).await?;
            schema::table(codes, |t| {
                t.date("born").nullable().using("to_date(born, 'DD/MM/YYYY')").change();
            })
            .await?;
            let born: Vec<Option<Date>> = db::table(codes).pluck("born").await?;
            assert_eq!(born, [Some(date(2024, 1, 2)); 2]);
        }
        Ok(())
    });
}

#[test]
fn full_text_indexes_serve_searches() {
    use samavaya::Dialect;
    use samavaya::driver::Connection as _;
    use samavaya::driver::postgres::{PgConnection, Postgres};
    use samavaya::driver::{AssertSqlSafe, query, query_scalar};

    let posts = "sb_full_text_posts";
    each_target("full-text", &[posts], async |kind| {
        schema::create(posts, |t| {
            t.id();
            t.string("title");
            t.text("body");
            t.full_text(["title", "body"]);
        })
        .await?;
        let indexes = schema::indexes(posts).await?;
        let full_text: Vec<_> = indexes
            .iter()
            .filter(|i| i.full_text)
            .map(|i| i.name.as_str())
            .collect();
        if kind == AnyKind::Sqlite {
            // SQLite leaves the index out, and can't search.
            assert!(full_text.is_empty(), "{indexes:?}");
            schema::table(posts, |t| t.drop_full_text(["title", "body"])).await?;
            return Ok(());
        }
        assert_eq!(full_text, ["sb_full_text_posts_title_body_fulltext"]);

        db::table(posts)
            .insert([
                values! { title: "Rust on a completion runtime", body: "Owned buffers everywhere." },
                values! { title: "Gardening", body: "Tomatoes like the sun." },
            ])
            .await?;
        let search = db::table(posts).filter(db::search(["title", "body"], "buffers"));
        let titles: Vec<String> = search.clone().pluck("title").await?;
        assert_eq!(titles, ["Rust on a completion runtime"]);

        if kind == AnyKind::Postgres {
            // The index's expression is the search's, so Postgres uses it.
            let url = std::env::var("SAMAVAYA_POSTGRES_URL").expect("set for Postgres");
            let mut conn = PgConnection::connect(&url).await?;
            query::<Postgres>(AssertSqlSafe("SET enable_seqscan = off".to_owned()))
                .execute(&mut conn)
                .await?;
            let sql = format!("EXPLAIN {}", search.to_sql(Dialect::Postgres)?);
            let plan: Vec<String> = query_scalar::<Postgres, String>(AssertSqlSafe(sql))
                .bind("buffers")
                .fetch_all(&mut conn)
                .await?;
            assert!(
                plan.iter()
                    .any(|line| line.contains("sb_full_text_posts_title_body_fulltext")),
                "{plan:#?}"
            );
            conn.close().await?;
        }

        schema::table(posts, |t| t.drop_full_text(["title", "body"])).await?;
        assert!(!schema::indexes(posts).await?.iter().any(|i| i.full_text));
        Ok(())
    });
}

#[test]
fn unsigned_keys_and_columns_read_as_signed_types() {
    let (owners, pets) = ("sb_unsigned_owners", "sb_unsigned_pets");
    each_target("unsigned", &[pets, owners], async |kind| {
        schema::create(owners, |t| {
            t.id();
            t.integer("votes").unsigned().default(0);
        })
        .await?;
        // Keys and foreign ids match, so the foreign key is accepted on MySQL too.
        schema::create(pets, |t| {
            t.id();
            t.foreign_id("owner_id").constrained_on(owners);
            t.nullable_morphs("taggable");
        })
        .await?;

        let owner: i64 = db::table(owners).insert_get_id(values! { votes: 3 }, "id").await?;
        db::table(pets).insert(values! { owner_id: owner }).await?;
        let read: (i64, i32) = db::table(owners).select(["id", "votes"]).sole().await?;
        assert_eq!(read, (owner, 3));

        let columns = schema::columns(owners).await?;
        let votes = columns.iter().find(|c| c.name == "votes").unwrap();
        if kind == AnyKind::MySql {
            assert!(votes.full_type.contains("unsigned"), "{votes:?}");
            assert!(
                db::table(owners).insert(values! { votes: -1 }).await.is_err(),
                "an unsigned column refuses negative values"
            );
        } else {
            assert!(!votes.full_type.contains("unsigned"), "{votes:?}");
        }
        Ok(())
    });
}

#[samavaya::model::model(table = "sb_precision_events", soft_deletes)]
pub struct PrecisionEvent {
    pub id: i64,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

#[test]
fn time_precision_per_connection_and_column() {
    use samavaya::Dialect;
    use samavaya::db::Pools;
    use samavaya::model::create;

    let events = "sb_precision_events";
    for (kind, url) in targets("precision") {
        let name = format!("schema-precision-{kind:?}");
        run(async {
            let pool = AnyPool::connect(&url).await.expect("connect");
            db::register(&name, Pools::new(pool).time_precision(0).expect("in range"));
            let scenario = async || {
                schema::drop_if_exists(events).await?;
                let create = schema::create(events, |t| {
                    t.id();
                    t.string("name");
                    t.timestamps();
                    t.soft_deletes();
                    t.timestamp("noted_at").precision(3).nullable().use_current();
                });
                // The connection's precision shows in the SQL too.
                let sql = create.to_sql(Dialect::Postgres)?;
                assert!(sql[0].contains("\"created_at\" TIMESTAMP(0) WITH TIME ZONE"), "{sql:?}");
                assert!(sql[0].contains("\"noted_at\" TIMESTAMP(3) WITH TIME ZONE"), "{sql:?}");
                let sql = create.to_sql(Dialect::MySql)?;
                assert!(
                    sql[0].contains("`noted_at` DATETIME(3) NULL DEFAULT CURRENT_TIMESTAMP(3)"),
                    "{sql:?}"
                );
                create.await?;

                if kind != AnyKind::Sqlite {
                    let columns = schema::columns(events).await?;
                    let full_type = |name: &str| columns.iter().find(|c| c.name == name).unwrap().full_type.clone();
                    assert!(full_type("created_at").contains('0') || full_type("created_at") == "datetime");
                    assert!(full_type("noted_at").contains('3'), "{}", full_type("noted_at"));
                }

                // Models cut their timestamps to the connection's precision, so they match their rows.
                for name in ["a", "b", "c"] {
                    let event = create!(PrecisionEvent { name }).await?;
                    assert_eq!(event.created_at.subsec_nanosecond(), 0);
                    let stored = PrecisionEvent::query().find(event.id).await?.expect("stored");
                    assert_eq!(stored, event);
                    event.delete().await?;
                    let trashed = PrecisionEvent::query()
                        .with_trashed()
                        .find(stored.id)
                        .await?
                        .expect("trashed");
                    assert_eq!(trashed.deleted_at.expect("trashed").subsec_nanosecond(), 0);
                }
                schema::drop(events).await
            };
            let result = db::using_connection(&name, scenario()).await;
            db::unregister(&name).expect("registered").close();
            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
    assert!(
        Pools::new(AnyPool::connect_lazy("sqlite::memory:").unwrap())
            .time_precision(7)
            .is_err()
    );
}
