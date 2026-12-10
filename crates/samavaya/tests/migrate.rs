//! The migration runner against real databases.
//!
//! Each scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. Tests share the process-wide registry
//! and the servers' databases, so each uses connection, table and migrations table names of its
//! own.

#![cfg(all(feature = "migrate", feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya::db::{self, Connection, Transaction};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::migrate::{Migration, MigrationState, MigrationStatus, Migrator, migrations};
use samavaya::{Error, Result, schema, values};

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets(test: &str) -> Vec<(AnyKind, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-migrate-{test}-{}.db", std::process::id()));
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
/// the tables named `tables`, children first. The scenario gets the connection's name.
fn each_target(test: &str, tables: &[&str], scenario: impl AsyncFn(AnyKind, String) -> Result<()>) {
    for (kind, url) in targets(test) {
        let name = format!("migrate-{test}-{kind:?}");
        run(async {
            db::register(&name, AnyPool::connect(&url).await.expect("connect"));
            let drop = async || {
                for table in tables {
                    schema::drop_if_exists(table).await.expect("drop");
                }
            };
            db::using_connection(&name, drop()).await;

            let result = db::using_connection(&name, scenario(kind, name.clone())).await;

            db::using_connection(&name, drop()).await;
            db::unregister(&name).expect("registered").close();
            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

fn create(table: &'static str) -> Migration {
    Migration::new(format!("2026_01_01_000000_create_{table}"))
        .up(async move |_: &mut Transaction<'_>| {
            schema::create(table, |t| {
                t.id();
                t.string("name");
            })
            .await
        })
        .down(async move |_: &mut Transaction<'_>| schema::drop(table).await)
}

fn add_column(table: &'static str, column: &'static str, at: &str) -> Migration {
    Migration::new(format!("{at}_add_{column}_to_{table}"))
        .up(async move |_: &mut Transaction<'_>| {
            schema::table(table, |t| {
                t.integer(column).default(0);
            })
            .await
        })
        .down(async move |_: &mut Transaction<'_>| schema::table(table, |t| t.drop_column(column)).await)
}

fn states(statuses: &[MigrationStatus]) -> Vec<(&str, MigrationState, Option<i64>)> {
    statuses.iter().map(|s| (s.name.as_str(), s.state, s.batch)).collect()
}

#[test]
fn migrates_in_batches_and_rolls_back() {
    let table = "mg_batch_widgets";
    let migrations = "mg_batch_migrations";
    each_target("batch", &[table, migrations], async |_, _| {
        let first = Migrator::new()
            .table(migrations)
            .add(add_column(table, "size", "2026_01_02_000000"))
            .add(create(table));
        assert_eq!(
            states(&first.status().await?),
            [
                (
                    "2026_01_01_000000_create_mg_batch_widgets",
                    MigrationState::Pending,
                    None
                ),
                (
                    "2026_01_02_000000_add_size_to_mg_batch_widgets",
                    MigrationState::Pending,
                    None
                ),
            ]
        );

        // Name order, whatever the order added.
        assert_eq!(
            first.migrate().await?,
            [
                "2026_01_01_000000_create_mg_batch_widgets",
                "2026_01_02_000000_add_size_to_mg_batch_widgets"
            ]
        );
        assert!(schema::has_column(table, "size").await?);
        assert!(first.migrate().await?.is_empty(), "nothing is pending");

        let second = first.clone().add(add_column(table, "weight", "2026_01_03_000000"));
        assert_eq!(
            second.migrate().await?,
            ["2026_01_03_000000_add_weight_to_mg_batch_widgets"]
        );
        assert_eq!(
            states(&second.status().await?).iter().map(|s| s.2).collect::<Vec<_>>(),
            [Some(1), Some(1), Some(2)]
        );

        // `rollback` reverts the last batch, `rollback_steps` the last migrations.
        assert_eq!(
            second.rollback().await?,
            ["2026_01_03_000000_add_weight_to_mg_batch_widgets"]
        );
        assert!(!schema::has_column(table, "weight").await?);
        assert_eq!(
            second.rollback_steps(1).await?,
            ["2026_01_02_000000_add_size_to_mg_batch_widgets"]
        );
        assert!(!schema::has_column(table, "size").await?);

        // `refresh` reverts everything and applies it again, as one batch.
        assert_eq!(second.refresh().await?.len(), 3);
        assert!(
            states(&second.status().await?)
                .iter()
                .all(|s| s.1 == MigrationState::Applied && s.2 == Some(1))
        );

        // `reset` reverts everything, newest first.
        assert_eq!(
            second.reset().await?,
            [
                "2026_01_03_000000_add_weight_to_mg_batch_widgets",
                "2026_01_02_000000_add_size_to_mg_batch_widgets",
                "2026_01_01_000000_create_mg_batch_widgets"
            ]
        );
        assert!(!schema::has_table(table).await?);
        assert!(second.rollback().await?.is_empty());
        Ok(())
    });
}

#[test]
fn refuses_changed_migrations_until_repaired() {
    let table = "mg_changed_widgets";
    let migrations = "mg_changed_migrations";
    each_target("changed", &[table, migrations], async |_, _| {
        let migrator = Migrator::new().table(migrations).add(create(table).checksum("aaaa"));
        migrator.migrate().await?;

        let edited = Migrator::new()
            .table(migrations)
            .add(create(table).checksum("bbbb"))
            .add(add_column(table, "size", "2026_01_02_000000"));
        assert_eq!(
            states(&edited.status().await?)[0],
            (
                "2026_01_01_000000_create_mg_changed_widgets",
                MigrationState::Changed,
                Some(1)
            )
        );
        match edited.migrate().await {
            Err(Error::MigrationsChanged(names)) => {
                assert_eq!(names, ["2026_01_01_000000_create_mg_changed_widgets"]);
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(!schema::has_column(table, "size").await?, "nothing ran");

        assert_eq!(edited.repair().await?, ["2026_01_01_000000_create_mg_changed_widgets"]);
        assert!(edited.repair().await?.is_empty());
        assert_eq!(edited.migrate().await?.len(), 1);

        // Without checksums, nothing counts as changed.
        let unchecked =
            Migrator::new()
                .table(migrations)
                .add(create(table))
                .add(add_column(table, "size", "2026_01_02_000000"));
        assert!(unchecked.migrate().await?.is_empty());
        Ok(())
    });
}

#[test]
fn stops_at_failures_and_irreversible_migrations() {
    let table = "mg_fail_widgets";
    let migrations = "mg_fail_migrations";
    each_target("fail", &[table, migrations], async |kind, _| {
        let failing = Migration::new("2026_01_02_000000_fail").up(async move |_: &mut Transaction<'_>| {
            db::table(table).insert(values! { name: "partial" }).await?;
            Err(Error::Schema("on purpose".into()))
        });
        let migrator = Migrator::new()
            .table(migrations)
            .add(create(table))
            .add(failing)
            .add(add_column(table, "size", "2026_01_03_000000"));
        match migrator.migrate().await {
            Err(Error::MigrationFailed { migration, source }) => {
                assert_eq!(migration, "2026_01_02_000000_fail");
                assert!(matches!(*source, Error::Schema(_)));
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        // The migration before it stays applied; the failed one's work rolls back where the
        // database can; the one after it doesn't run.
        let status = migrator.status().await?;
        let status = states(&status);
        assert_eq!(status[0].1, MigrationState::Applied);
        assert_eq!(status[1].1, MigrationState::Pending);
        assert_eq!(status[2].1, MigrationState::Pending);
        assert_eq!(db::table(table).count().await?, 0, "{kind:?}");
        assert!(!schema::has_column(table, "size").await?);

        // A migration without `down` stops a rollback, and so does one no longer declared.
        let irreversible = Migrator::new()
            .table(migrations)
            .add(create(table))
            .add(Migration::new("2026_01_02_000000_one_way").up(async |_: &mut Transaction<'_>| Ok(())));
        assert_eq!(irreversible.migrate().await?, ["2026_01_02_000000_one_way"]);
        match irreversible.rollback().await {
            Err(Error::Irreversible { migration, why }) => {
                assert_eq!(migration, "2026_01_02_000000_one_way");
                assert_eq!(why, "it has no `down`");
            }
            other => panic!("expected irreversible, got {other:?}"),
        }
        let forgotten = Migrator::new().table(migrations).add(create(table));
        assert_eq!(
            states(&forgotten.status().await?)[1],
            ("2026_01_02_000000_one_way", MigrationState::Missing, Some(2))
        );
        assert!(matches!(forgotten.rollback().await, Err(Error::Irreversible { .. })));
        Ok(())
    });
}

#[test]
fn runs_migrations_without_transactions_and_out_of_order() {
    let table = "mg_order_widgets";
    let migrations = "mg_order_migrations";
    each_target("order", &[table, migrations], async |_, _| {
        let index = Migration::new("2026_01_03_000000_index_name")
            .up_without_transaction(async |conn: &Connection| {
                conn.schema()
                    .table(table, |t| {
                        t.index("name");
                    })
                    .await
            })
            .down_without_transaction(async |conn: &Connection| {
                conn.schema().table(table, |t| t.drop_index(["name"])).await
            });
        let migrator = Migrator::new().table(migrations).add(create(table)).add(index);
        migrator.migrate().await?;
        assert!(schema::has_index(table, ["name"]).await?);

        // A migration merged from a branch, named before applied ones, still runs.
        let merged = migrator.clone().add(add_column(table, "size", "2026_01_02_000000"));
        assert_eq!(
            states(&merged.status().await?)[1],
            (
                "2026_01_02_000000_add_size_to_mg_order_widgets",
                MigrationState::OutOfOrder,
                None
            )
        );
        assert_eq!(
            merged.migrate().await?,
            ["2026_01_02_000000_add_size_to_mg_order_widgets"]
        );

        assert_eq!(merged.reset().await?.len(), 3);
        assert!(!schema::has_table(table).await?);
        Ok(())
    });
}

/// The URL of a schema (Postgres) or database (MySQL) of the test's own, made empty, since
/// `fresh` drops every table; SQLite's file is the test's own already.
async fn isolated(kind: AnyKind, url: &str, name: &str) -> String {
    use samavaya::driver::{AssertSqlSafe, raw_sql};

    let pool = AnyPool::connect(url).await.expect("connect");
    let url = match kind {
        AnyKind::Postgres => {
            raw_sql(AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS {name} CASCADE; CREATE SCHEMA {name}"
            )))
            .execute(&pool)
            .await
            .expect("schema");
            let separator = if url.contains('?') { '&' } else { '?' };
            format!("{url}{separator}options=-c%20search_path%3D{name}")
        }
        AnyKind::MySql => {
            raw_sql(AssertSqlSafe(format!(
                "DROP DATABASE IF EXISTS {name}; CREATE DATABASE {name}"
            )))
            .execute(&pool)
            .await
            .expect("database");
            with_database(url, name)
        }
        _ => url.to_owned(),
    };
    pool.close();
    url
}

/// `url`, naming the database `name` instead.
fn with_database(url: &str, name: &str) -> String {
    let (base, query) = url.split_once('?').map_or((url, None), |(b, q)| (b, Some(q)));
    let base = &base[..base.rfind('/').expect("a database in the URL")];
    match query {
        Some(query) => format!("{base}/{name}?{query}"),
        None => format!("{base}/{name}"),
    }
}

/// Makes an empty database named `name` (a file, on SQLite), returning its URL. Postgres needs a
/// whole database, not a schema, since `pg_dump` dumps them all.
async fn own_database(kind: AnyKind, url: &str, name: &str) -> String {
    use samavaya::driver::{AssertSqlSafe, raw_sql};

    match kind {
        AnyKind::Postgres => {
            let pool = AnyPool::connect(url).await.expect("connect");
            for sql in [
                format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
                format!("CREATE DATABASE {name}"),
            ] {
                raw_sql(AssertSqlSafe(sql)).execute(&pool).await.expect("database");
            }
            pool.close();
            with_database(url, name)
        }
        AnyKind::MySql => isolated(kind, url, name).await,
        _ => {
            let path = sqlite_file(name);
            let _ = std::fs::remove_file(&path);
            format!("sqlite://{}?mode=rwc", path.display())
        }
    }
}

fn sqlite_file(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("{name}-{}.db", std::process::id()))
}

/// Drops the database [`own_database`] made.
async fn drop_own_database(kind: AnyKind, url: &str, name: &str) {
    use samavaya::driver::{AssertSqlSafe, raw_sql};

    match kind {
        AnyKind::Postgres => {
            let pool = AnyPool::connect(url).await.expect("connect");
            raw_sql(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")))
                .execute(&pool)
                .await
                .expect("drop");
            pool.close();
        }
        AnyKind::MySql => drop_isolated(kind, url, name).await,
        _ => {
            let _ = std::fs::remove_file(sqlite_file(name));
        }
    }
}

/// Drops the schema or database [`isolated`] made.
async fn drop_isolated(kind: AnyKind, url: &str, name: &str) {
    use samavaya::driver::{AssertSqlSafe, raw_sql};

    let sql = match kind {
        AnyKind::Postgres => format!("DROP SCHEMA IF EXISTS {name} CASCADE"),
        AnyKind::MySql => format!("DROP DATABASE IF EXISTS {name}"),
        _ => return,
    };
    let pool = AnyPool::connect(url).await.expect("connect");
    raw_sql(AssertSqlSafe(sql)).execute(&pool).await.expect("drop");
    pool.close();
}

#[test]
fn fresh_drops_every_table_first() {
    let (table, stray) = ("mg_fresh_widgets", "mg_fresh_stray");
    let migrations = "mg_fresh_migrations";
    for (kind, url) in targets("fresh") {
        let name = format!("migrate-fresh-{kind:?}");
        run(async {
            let own = isolated(kind, &url, "samavaya_mg_fresh").await;
            db::register(&name, AnyPool::connect(&own).await.expect("connect"));
            let result = db::using_connection(&name, fresh(table, stray, migrations)).await;
            db::using_connection(&name, async {
                for table in [stray, table, migrations] {
                    schema::drop_if_exists(table).await.expect("drop");
                }
            })
            .await;
            db::unregister(&name).expect("registered").close();
            drop_isolated(kind, &url, "samavaya_mg_fresh").await;
            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

async fn fresh(table: &'static str, stray: &'static str, migrations: &'static str) -> Result<()> {
    {
        let migrator = Migrator::new().table(migrations).add(create(table));
        migrator.migrate().await?;
        db::table(table).insert(values! { name: "kept?" }).await?;
        schema::create(stray, |t| {
            t.id();
            t.foreign_id("widget_id").constrained_on(table);
        })
        .await?;

        assert_eq!(migrator.fresh().await?, ["2026_01_01_000000_create_mg_fresh_widgets"]);
        assert!(!schema::has_table(stray).await?);
        assert_eq!(db::table(table).count().await?, 0);
        assert_eq!(states(&migrator.status().await?)[0].1, MigrationState::Applied);
        Ok(())
    }
}

#[test]
fn sqlite_migrations_can_recreate_referenced_tables() {
    let (parents, children) = ("mg_fk_parents", "mg_fk_children");
    let migrations = "mg_fk_migrations";
    each_target("fk", &[children, parents, migrations], async |_, _| {
        let tables = Migration::new("2026_01_01_000000_create_tables").up(async move |_: &mut Transaction<'_>| {
            schema::create(parents, |t| {
                t.id();
                t.string("name");
            })
            .await?;
            schema::create(children, |t| {
                t.id();
                t.foreign_id("parent_id").constrained_on(parents).cascade_on_delete();
            })
            .await?;
            db::table(parents).insert(values! { name: "p" }).await?;
            let id: i64 = db::table(parents).value("id").await?.unwrap();
            db::table(children).insert(values! { parent_id: id }).await?;
            Ok(())
        });
        // SQLite recreates `parents`, which `children` references.
        let change = Migration::new("2026_01_02_000000_change_name").up(async move |_: &mut Transaction<'_>| {
            schema::table(parents, |t| {
                t.string("name").length(50).nullable().change();
            })
            .await
        });
        Migrator::new()
            .table(migrations)
            .add(tables)
            .add(change)
            .migrate()
            .await?;
        assert_eq!(db::table(children).count().await?, 1, "the children's rows survive");
        assert_eq!(schema::foreign_keys(children).await?.len(), 1);
        Ok(())
    });
}

#[test]
fn concurrent_runs_apply_each_migration_once() {
    let table = "mg_lock_widgets";
    let migrations = "mg_lock_migrations";
    each_target("lock", &[table, migrations], async |_, name| {
        let migrator = Migrator::new()
            .connection(&name)
            .table(migrations)
            .add(create(table))
            .add(add_column(table, "size", "2026_01_02_000000"));
        let a = karmaio::runtime::spawn_local({
            let migrator = migrator.clone();
            async move { migrator.migrate().await }
        });
        let b = karmaio::runtime::spawn_local({
            let migrator = migrator.clone();
            async move { migrator.migrate().await }
        });
        let (a, b) = (a.await.expect("task")?, b.await.expect("task")?);
        assert_eq!(a.len() + b.len(), 2, "{a:?} {b:?}");
        assert!(a.is_empty() || b.is_empty(), "one run applies both: {a:?} {b:?}");
        Ok(())
    });
}

#[test]
fn embeds_a_directory_of_migrations() {
    let migrations = "mg_macro_migrations";
    each_target("macro", &["mg_macro_authors", migrations], async |_, _| {
        let migrator = migrations!("tests/migrations").table(migrations);
        let names: Vec<_> = migrator.migrations().iter().map(|m| m.name().to_owned()).collect();
        assert_eq!(
            names,
            [
                "2026_01_01_000000_create_mg_authors",
                "2026_01_02_000000_index_mg_authors"
            ]
        );
        assert_eq!(migrator.migrate().await?.len(), 2);
        assert!(schema::has_index("mg_macro_authors", ["name"]).await?);
        assert!(
            states(&migrator.status().await?)
                .iter()
                .all(|s| s.1 == MigrationState::Applied)
        );

        // The second has no `down`.
        assert!(matches!(migrator.rollback().await, Err(Error::Irreversible { .. })));
        Ok(())
    });
}

#[test]
fn dumps_the_schema_and_loads_it_into_empty_databases() {
    for (kind, url) in targets("dump") {
        let (a, b) = ("samavaya_mg_dump_a", "samavaya_mg_dump_b");
        let file = std::env::temp_dir().join(format!("samavaya-mg-dump-{kind:?}-{}.sql", std::process::id()));
        let (name_a, name_b) = (format!("migrate-dump-a-{kind:?}"), format!("migrate-dump-b-{kind:?}"));
        run(async {
            let url_a = own_database(kind, &url, a).await;
            let url_b = own_database(kind, &url, b).await;
            let _ = std::fs::remove_file(&file);
            db::register(&name_a, AnyPool::connect(&url_a).await.expect("connect"));
            db::register(&name_b, AnyPool::connect(&url_b).await.expect("connect"));

            let result = dump_and_load(&name_a, &name_b, &file).await;

            db::unregister(&name_a).expect("registered").close();
            db::unregister(&name_b).expect("registered").close();
            drop_own_database(kind, &url, a).await;
            drop_own_database(kind, &url, b).await;
            let _ = std::fs::remove_file(&file);
            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

async fn dump_and_load(a: &str, b: &str, file: &std::path::Path) -> Result<()> {
    let widgets = "mg_dump_widgets";
    let old = || {
        Migrator::new()
            .schema_file(file)
            .add(create(widgets))
            .add(add_column(widgets, "size", "2026_01_02_000000"))
    };
    assert!(
        old().connection(a).dump_schema().await.is_ok(),
        "a database without migrations can be dumped"
    );
    std::fs::remove_file(file).expect("dumped");
    assert_eq!(old().connection(a).migrate().await?.len(), 2);
    db::using_connection(a, db::table(widgets).insert(values! { name: "not dumped" })).await?;
    old().connection(a).dump_schema().await?;
    let dump = std::fs::read_to_string(file).expect("dumped");
    assert!(
        dump.contains(widgets) && dump.contains("2026_01_02_000000_add_size_to_mg_dump_widgets"),
        "{dump}"
    );
    assert!(
        !dump.contains("not dumped"),
        "only the migrations table's rows are dumped"
    );

    // The dumped migrations were deleted, and a new one follows.
    let gadgets = "2026_01_03_000000_create_mg_dump_gadgets";
    let new = || {
        Migrator::new().schema_file(file).connection(b).add(
            Migration::new(gadgets)
                .up(async |_: &mut Transaction<'_>| {
                    schema::create("mg_dump_gadgets", |t| {
                        t.id();
                    })
                    .await
                })
                .down(async |_: &mut Transaction<'_>| schema::drop("mg_dump_gadgets").await),
        )
    };
    assert_eq!(new().migrate().await?, [gadgets], "the dump is loaded first");
    db::using_connection(b, async {
        assert!(schema::has_column(widgets, "size").await?);
        assert_eq!(db::table(widgets).count().await?, 0);
        Ok::<_, Error>(())
    })
    .await?;
    let statuses = new().status().await?;
    assert_eq!(
        states(&statuses),
        [
            (
                "2026_01_01_000000_create_mg_dump_widgets",
                MigrationState::Missing,
                Some(1)
            ),
            (
                "2026_01_02_000000_add_size_to_mg_dump_widgets",
                MigrationState::Missing,
                Some(1)
            ),
            (gadgets, MigrationState::Applied, Some(2)),
        ]
    );
    assert!(new().migrate().await?.is_empty());

    // `fresh` loads it again; other runs don't, and stop at the dumped migrations.
    assert_eq!(new().fresh().await?, [gadgets]);
    assert_eq!(new().rollback().await?, [gadgets]);
    assert!(matches!(new().rollback().await, Err(Error::Irreversible { .. })));
    Ok(())
}
