//! Migrations: versioned changes to a database's schema, applied in order and recorded in a
//! migrations table (decision 0015).
//!
//! Each migration is a Rust file in a directory, named for when it was made so names sort in
//! creation order, which [`migrations!`] embeds at compile time:
//!
//! ```rust,ignore
//! // migrations/2026_12_10_120000_create_posts.rs
//! use samavaya::db::Transaction;
//! use samavaya::schema;
//!
//! pub async fn up(_tx: &mut Transaction<'_>) -> samavaya::Result<()> {
//!     schema::create("posts", |t| {
//!         t.id();
//!         t.string("title");
//!         t.timestamps();
//!     })
//!     .await
//! }
//!
//! pub async fn down(_tx: &mut Transaction<'_>) -> samavaya::Result<()> {
//!     schema::drop("posts").await
//! }
//! ```
//!
//! ```rust,ignore
//! samavaya::migrate::migrations!("migrations").migrate().await?;
//! ```
//!
//! A migration whose functions take `&mut Transaction<'_>` runs in a transaction, with its record
//! in the migrations table; one whose functions take `&Connection` runs without one, for
//! statements that can't run in a transaction such as Postgres's `CREATE INDEX CONCURRENTLY`,
//! and is recorded once it succeeds. Inside either, ambient queries and schema operations run on
//! the migrator's connection and join the migration's transaction. MySQL and MariaDB commit each
//! schema statement at once, so a migration that fails there may leave earlier statements
//! applied: keep each migration to one change.
//!
//! The macro reads the directory when the crate compiles, so a build script should rerun it
//! when the directory changes: `println!("cargo::rerun-if-changed=migrations");`.
//!
//! Without files, [`Migrator::add`] declares migrations directly:
//!
//! ```rust,no_run
//! # async fn example() -> samavaya::Result<()> {
//! use samavaya::db::Transaction;
//! use samavaya::migrate::{Migration, Migrator};
//! use samavaya::schema;
//!
//! Migrator::new()
//!     .add(
//!         Migration::new("2026_12_10_120000_create_posts")
//!             .up(async |_: &mut Transaction<'_>| {
//!                 schema::create("posts", |t| {
//!                     t.id();
//!                 })
//!                 .await
//!             })
//!             .down(async |_: &mut Transaction<'_>| schema::drop("posts").await),
//!     )
//!     .migrate()
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Runs
//!
//! A run holds a lock, so two processes don't migrate at once: an advisory lock on Postgres,
//! `GET_LOCK` on MySQL and MariaDB, and on SQLite a write transaction around the whole run, with
//! each migration in a savepoint inside it. SQLite's foreign keys are turned off for the run and
//! checked before it commits, so migrations can recreate tables other tables reference.
//!
//! The migrations table records each applied migration's checksum. [`Migrator::migrate`] refuses
//! to run while an applied migration has changed since it ran: revert the change, or accept it
//! with [`Migrator::repair`].
//!
//! # Schema dumps
//!
//! Once old migrations pile up, [`Migrator::dump_schema`] writes the database's schema and the
//! migrations table's rows to the [schema file](Migrator::schema_file), and the migrations it
//! records can be deleted. `migrate` on a database without the migrations table, such as a new
//! test database, loads the dump first, then applies the migrations after it. Dumps are made and
//! loaded with each database's own tools: `pg_dump` and `psql`, `mysqldump` and `mysql`, and
//! `sqlite3`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use samavaya_db::any::{Any, AnyConnection, AnyRow};
use samavaya_db::sql_str::SqlSafeStr;

/// Embeds the migrations in a directory, relative to the crate's `Cargo.toml`, and returns a
/// [`Migrator`] for them: `migrations!("migrations")`.
///
/// Each `.rs` file directly inside the directory is a migration named after the file. It defines
/// `pub async fn up` and optionally `pub async fn down`, each taking `&mut Transaction<'_>` or
/// `&Connection` and returning `samavaya::Result<()>`. Each migration's checksum is a hash of its
/// tokens, so formatting, comments, trailing commas and the order of imports don't change it.
pub use samavaya_macros::migrations;

use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::transaction::{self, Shared};
use crate::db::{self, Connection, Transaction};
use crate::error::{Error, Result};
use crate::query::parse_table;
use crate::schema::{Schema, inspect};
use crate::sql::push_ident;

mod dump;

type Running<'a> = Pin<Box<dyn Future<Output = Result<()>> + 'a>>;
type InTransaction = Rc<dyn for<'a, 'b> Fn(&'a mut Transaction<'b>) -> Running<'a>>;
type OnConnection = Rc<dyn for<'a> Fn(&'a Connection) -> Running<'a>>;

/// One direction of a migration.
#[derive(Clone)]
enum Body {
    Transaction(InTransaction),
    Connection(OnConnection),
}

/// Guides closure inference to the higher-ranked signature.
fn in_transaction<C>(c: C) -> C
where
    C: for<'a, 'b> Fn(&'a mut Transaction<'b>) -> Running<'a>,
{
    c
}

fn on_connection<C>(c: C) -> C
where
    C: for<'a> Fn(&'a Connection) -> Running<'a>,
{
    c
}

impl Body {
    fn transaction<F>(f: F) -> Self
    where
        F: AsyncFn(&mut Transaction<'_>) -> Result<()> + 'static,
    {
        let f = Rc::new(f);
        Body::Transaction(Rc::new(in_transaction(move |tx| {
            let f = Rc::clone(&f);
            Box::pin(async move { (*f)(tx).await })
        })))
    }

    fn connection<F>(f: F) -> Self
    where
        F: AsyncFn(&Connection) -> Result<()> + 'static,
    {
        let f = Rc::new(f);
        Body::Connection(Rc::new(on_connection(move |conn| {
            let f = Rc::clone(&f);
            Box::pin(async move { (*f)(conn).await })
        })))
    }
}

/// A migration: a name, which orders it among the others, and the functions that apply and
/// revert it.
#[derive(Clone)]
pub struct Migration {
    name: String,
    checksum: Option<String>,
    up: Option<Body>,
    down: Option<Body>,
}

impl fmt::Debug for Migration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Migration")
            .field("name", &self.name)
            .field("checksum", &self.checksum)
            .field("down", &self.down.is_some())
            .finish()
    }
}

impl Migration {
    /// A migration named `name`, which does nothing until given an [`up`](Self::up).
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            checksum: None,
            up: None,
            down: None,
        }
    }

    /// The migration's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Applies the migration with `up`, in a transaction with its record.
    #[must_use]
    pub fn up(mut self, up: impl AsyncFn(&mut Transaction<'_>) -> Result<()> + 'static) -> Self {
        self.up = Some(Body::transaction(up));
        self
    }

    /// Reverts the migration with `down`, in a transaction with the removal of its record.
    #[must_use]
    pub fn down(mut self, down: impl AsyncFn(&mut Transaction<'_>) -> Result<()> + 'static) -> Self {
        self.down = Some(Body::transaction(down));
        self
    }

    /// Applies the migration with `up`, outside a transaction; it is recorded once `up` succeeds.
    #[must_use]
    pub fn up_without_transaction(mut self, up: impl AsyncFn(&Connection) -> Result<()> + 'static) -> Self {
        self.up = Some(Body::connection(up));
        self
    }

    /// Reverts the migration with `down`, outside a transaction.
    #[must_use]
    pub fn down_without_transaction(mut self, down: impl AsyncFn(&Connection) -> Result<()> + 'static) -> Self {
        self.down = Some(Body::connection(down));
        self
    }

    /// Sets the checksum recorded when the migration runs, to notice later edits. Migrations
    /// without one are never reported as changed.
    #[must_use]
    pub fn checksum(mut self, checksum: impl Into<String>) -> Self {
        self.checksum = Some(checksum.into());
        self
    }
}

/// Where a migration stands, from [`Migrator::status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MigrationState {
    /// Applied, and unchanged since.
    Applied,
    /// Applied, but changed since: [`Migrator::migrate`] refuses to run until it is reverted or
    /// repaired.
    Changed,
    /// Not applied yet.
    Pending,
    /// Not applied yet, and named before an applied migration, as when merged from a branch.
    /// [`Migrator::migrate`] applies it.
    OutOfOrder,
    /// Applied, but no longer declared.
    Missing,
}

/// A migration's state, from [`Migrator::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MigrationStatus {
    /// The migration's name.
    pub name: String,
    /// Whether it is applied, pending, changed or missing.
    pub state: MigrationState,
    /// The run that applied it.
    pub batch: Option<i64>,
}

/// A migration recorded in the migrations table.
struct Applied {
    name: String,
    batch: i64,
    checksum: Option<String>,
}

/// Runs migrations against one connection, recording them in a migrations table.
#[derive(Clone, Debug)]
pub struct Migrator {
    migrations: Vec<Migration>,
    table: String,
    connection: Option<String>,
    schema_file: Option<PathBuf>,
}

impl Default for Migrator {
    fn default() -> Self {
        Self::new()
    }
}

impl Migrator {
    /// A migrator with no migrations, on the default connection, recording them in `migrations`.
    pub fn new() -> Self {
        Self {
            migrations: Vec::new(),
            table: "migrations".into(),
            connection: None,
            schema_file: None,
        }
    }

    /// Adds a migration. Migrations run in the order of their names, whatever the order added.
    #[must_use]
    #[allow(
        clippy::should_implement_trait,
        reason = "decision 0015 names the list API `add`; migrators don't sum"
    )]
    pub fn add(mut self, migration: Migration) -> Self {
        self.migrations.push(migration);
        self
    }

    /// Records migrations in the table `table` instead of `migrations`.
    #[must_use]
    pub fn table(mut self, table: &str) -> Self {
        self.table = table.to_owned();
        self
    }

    /// Runs on the connection registered as `name` instead of the default one.
    #[must_use]
    pub fn connection(mut self, name: &str) -> Self {
        self.connection = Some(name.to_owned());
        self
    }

    /// Keeps a schema dump at `path`: [`dump_schema`](Self::dump_schema) writes it, and
    /// [`migrate`](Self::migrate) and [`fresh`](Self::fresh) load it into a database without the
    /// migrations table, if the file exists, before applying the migrations the dump doesn't
    /// record. The file is read when it is loaded, so a new dump needs no rebuild.
    ///
    /// Loading a dump runs `psql` on Postgres and `mysql` (or MariaDB's `mariadb`) on MySQL and
    /// MariaDB, which must be on `PATH`; SQLite loads it through the migrator's connection. A
    /// dump is one database's SQL, so keep one per database, such as `schema/postgres.sql`.
    #[must_use]
    pub fn schema_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.schema_file = Some(path.into());
        self
    }

    /// The migrations, in the order they run.
    pub fn migrations(&self) -> Vec<&Migration> {
        let mut migrations: Vec<_> = self.migrations.iter().collect();
        migrations.sort_by(|a, b| a.name.cmp(&b.name));
        migrations
    }

    fn connection_handle(&self) -> Result<Connection> {
        match &self.connection {
            Some(name) => db::connection(name),
            None => db::default_connection(),
        }
    }

    /// Applies every pending migration, in the order of their names, as one batch, and returns
    /// their names.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MigrationsChanged`] before running anything if applied migrations changed
    /// since they ran, and [`Error::MigrationFailed`] if a migration fails; the migrations before
    /// it stay applied.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        self.locked(true, async |run| run.migrate().await).await
    }

    /// Reverts the last batch of migrations, newest first, and returns their names.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Irreversible`] at a migration without a `down`, or no longer declared, and
    /// [`Error::MigrationFailed`] if a migration fails; the migrations reverted before it stay
    /// reverted.
    pub async fn rollback(&self) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            let applied = run.applied().await?;
            let last = applied.iter().map(|a| a.batch).max();
            let batch: Vec<_> = applied.into_iter().filter(|a| Some(a.batch) == last).collect();
            run.revert(batch).await
        })
        .await
    }

    /// Reverts the last `steps` migrations, newest first, and returns their names.
    ///
    /// # Errors
    ///
    /// As for [`rollback`](Self::rollback).
    pub async fn rollback_steps(&self, steps: usize) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            let mut applied = run.applied().await?;
            let keep = applied.len().saturating_sub(steps);
            run.revert(applied.split_off(keep)).await
        })
        .await
    }

    /// Reverts every applied migration, newest first, and returns their names.
    ///
    /// # Errors
    ///
    /// As for [`rollback`](Self::rollback).
    pub async fn reset(&self) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            let applied = run.applied().await?;
            run.revert(applied).await
        })
        .await
    }

    /// Reverts every applied migration, then applies them all again, and returns the names
    /// applied.
    ///
    /// # Errors
    ///
    /// As for [`reset`](Self::reset) and [`migrate`](Self::migrate).
    pub async fn refresh(&self) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            let applied = run.applied().await?;
            run.revert(applied).await?;
            run.migrate().await
        })
        .await
    }

    /// Drops every table, without reverting migrations, then applies every migration, and
    /// returns their names.
    ///
    /// # Errors
    ///
    /// Returns an error if a table can't be dropped, and as for [`migrate`](Self::migrate).
    pub async fn fresh(&self) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            // The migrations table goes too, and starts again empty.
            Schema::pinned(run.shared.clone()).drop_all_tables().await?;
            run.ensure_table(true).await?;
            run.migrate().await
        })
        .await
    }

    /// Records the current checksums of applied migrations that changed since they ran, accepting
    /// the changes, and returns their names.
    ///
    /// # Errors
    ///
    /// Returns an error if the migrations table can't be read or updated.
    pub async fn repair(&self) -> Result<Vec<String>> {
        self.locked(false, async |run| {
            let applied = run.applied().await?;
            let mut repaired = Vec::new();
            for migration in self.migrations() {
                let Some(checksum) = &migration.checksum else {
                    continue;
                };
                if let Some(applied) = applied.iter().find(|a| a.name == migration.name)
                    && applied.checksum.as_ref() != Some(checksum)
                {
                    run.statement(
                        &format!("UPDATE {} SET checksum = $1 WHERE migration = $2", run.table),
                        &[checksum.clone(), migration.name.clone()],
                    )
                    .await?;
                    repaired.push(migration.name.clone());
                }
            }
            Ok(repaired)
        })
        .await
    }

    /// Writes a dump of the database to the [schema file](Self::schema_file): every table,
    /// index, view and routine it has, then the rows of the migrations table. Once a dump records
    /// them, the migrations it covers can be deleted; databases that already ran them list them
    /// as [`Missing`](MigrationState::Missing), which `migrate` passes over.
    ///
    /// Dumps are made with each database's own tools, which must be on `PATH`: `pg_dump` on
    /// Postgres, `mysqldump` (or MariaDB's `mariadb-dump`) on MySQL and MariaDB, and `sqlite3`
    /// on SQLite, which can't dump an in-memory database. The tools connect as the pool's
    /// connections do, with the password in their environment (Postgres) or in an option file
    /// only its owner can read (MySQL), never on their command line; TLS certificates aren't
    /// passed on, so set them through the tools' own environment variables.
    ///
    /// # Errors
    ///
    /// Returns an error if no schema file is set, a tool is missing or fails, or the file can't
    /// be written.
    pub async fn dump_schema(&self) -> Result<()> {
        let Some(path) = &self.schema_file else {
            return Err(Error::Schema("dump_schema needs a schema file".into()));
        };
        dump::dump(&self.connection_handle()?, &self.table, path).await
    }

    /// Every migration, declared or applied, in the order of their names, with where it stands.
    ///
    /// # Errors
    ///
    /// Returns an error if the migrations table can't be read.
    pub async fn status(&self) -> Result<Vec<MigrationStatus>> {
        let connection = self.connection_handle()?;
        let applied = if crate::schema::on(&connection).has_table(&self.table).await? {
            let mut conn = Box::pin(connection.pool().acquire()).await?;
            let dialect = Any::dialect(&conn);
            read_applied(&mut conn, dialect, &quoted_table(&self.table, dialect)).await?
        } else {
            Vec::new()
        };
        Ok(status(&self.migrations(), &applied))
    }

    /// Runs `work` holding the migration lock, with the migrator's connection as the default.
    /// `load` loads the schema dump if the migrations table doesn't exist yet.
    async fn locked<T>(&self, load: bool, work: impl AsyncFnOnce(&Run<'_>) -> Result<T>) -> Result<T> {
        let mut names: Vec<_> = self.migrations.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        if let Some(pair) = names.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(Error::Schema(format!("two migrations are named `{}`", pair[0])));
        }

        let connection = self.connection_handle()?;
        let shared = Shared::pin(connection.entry()).await?;
        let dialect = Any::dialect(&*shared.lock().await?);
        let run = Run {
            migrator: self,
            connection,
            shared,
            dialect,
            table: quoted_table(&self.table, dialect),
        };

        let name = run.connection.name().to_owned();
        if dialect != Dialect::Sqlite {
            run.lock().await?;
            let result = db::using_connection(&name, async {
                run.ensure_table(load).await?;
                work(&run).await
            })
            .await;
            let unlocked = run.unlock().await;
            let value = result?;
            unlocked?;
            return Ok(value);
        }

        // SQLite: one write transaction for the run, with foreign keys off and checked at the end.
        let keys = get_flag(
            &run.query("SELECT foreign_keys AS flag FROM pragma_foreign_keys", &[])
                .await?,
        )?;
        if keys {
            run.statement("PRAGMA foreign_keys = OFF", &[]).await?;
        }
        let result = async {
            let mut root = run
                .shared
                .begin_level_with(Some("BEGIN IMMEDIATE".into_sql_str()))
                .await?;
            let result = root
                .scope(db::using_connection(&name, async {
                    run.ensure_table(load).await?;
                    work(&run).await
                }))
                .await;
            if keys {
                let violations = run.query("SELECT * FROM pragma_foreign_key_check", &[]).await?;
                if !violations.is_empty() {
                    root.rollback().await?;
                    return Err(Error::Schema(
                        "the migrations would leave rows that break foreign keys; nothing was applied".into(),
                    ));
                }
            }
            // Migrations applied before a failure stay applied, as on other databases.
            root.commit().await?;
            result
        }
        .await;
        if keys {
            run.statement("PRAGMA foreign_keys = ON", &[]).await?;
        }
        result
    }
}

/// A run of the migrator, holding its lock on one connection.
struct Run<'m> {
    migrator: &'m Migrator,
    connection: Connection,
    /// The connection holding the lock, where transactions and records go.
    shared: Rc<Shared>,
    dialect: Dialect,
    /// The migrations table, quoted.
    table: String,
}

impl Run<'_> {
    async fn query(&self, sql: &str, params: &[String]) -> Result<Vec<AnyRow>> {
        let mut conn = self.shared.lock().await?;
        inspect::query(&mut conn, self.dialect, sql, params).await
    }

    async fn statement(&self, sql: &str, params: &[String]) -> Result<()> {
        self.query(sql, params).await.map(drop)
    }

    /// The name of the lock, made from the migrations table's.
    fn lock_name(&self) -> String {
        format!("samavaya_migrations:{}", self.migrator.table)
    }

    async fn lock(&self) -> Result<()> {
        let name = [self.lock_name()];
        if self.dialect == Dialect::Postgres {
            self.statement(
                "SELECT pg_advisory_lock(hashtext(current_database() || ':' || $1::text))",
                &name,
            )
            .await
        } else {
            // Lock names are server-wide and at most 64 characters. MariaDB can't wait without
            // a timeout, so this waits a minute at a time: `0` means the time ran out.
            loop {
                let rows = self
                    .query("SELECT GET_LOCK(SHA1(CONCAT(DATABASE(), ':', $1)), 60) AS flag", &name)
                    .await?;
                match rows.first().map(|row| Any::is_null(row, "flag")).transpose()? {
                    Some(false) if get_flag(&rows)? => return Ok(()),
                    Some(false) => continue,
                    _ => return Err(Error::Schema("couldn't take the migration lock".into())),
                }
            }
        }
    }

    async fn unlock(&self) -> Result<()> {
        let name = [self.lock_name()];
        if self.dialect == Dialect::Postgres {
            self.statement(
                "SELECT pg_advisory_unlock(hashtext(current_database() || ':' || $1::text))",
                &name,
            )
            .await
        } else {
            self.statement("SELECT RELEASE_LOCK(SHA1(CONCAT(DATABASE(), ':', $1)))", &name)
                .await
        }
    }

    /// Creates the migrations table if it doesn't exist, first loading the schema dump if `load`
    /// and there is one.
    async fn ensure_table(&self, load: bool) -> Result<()> {
        let schema = Schema::pinned(self.shared.clone());
        if schema.has_table(&self.migrator.table).await? {
            return Ok(());
        }
        if load
            && let Some(path) = &self.migrator.schema_file
            && path.exists()
        {
            dump::load(self, path).await?;
            if schema.has_table(&self.migrator.table).await? {
                return Ok(());
            }
        }
        schema
            .create(&self.migrator.table, |t| {
                t.id();
                t.string("migration").unique();
                t.big_integer("batch");
                t.string("checksum").length(64).nullable();
                t.timestamp("ran_at").nullable().use_current();
            })
            .await
    }

    async fn applied(&self) -> Result<Vec<Applied>> {
        let mut conn = self.shared.lock().await?;
        read_applied(&mut conn, self.dialect, &self.table).await
    }

    async fn migrate(&self) -> Result<Vec<String>> {
        let migrations = self.migrator.migrations();
        let applied = self.applied().await?;

        let changed: Vec<String> = status(&migrations, &applied)
            .into_iter()
            .filter(|s| s.state == MigrationState::Changed)
            .map(|s| s.name)
            .collect();
        if !changed.is_empty() {
            return Err(Error::MigrationsChanged(changed));
        }

        let batch = applied.iter().map(|a| a.batch).max().unwrap_or(0) + 1;
        let mut ran = Vec::new();
        for migration in migrations {
            if applied.iter().any(|a| a.name == migration.name) {
                continue;
            }
            let record = async || {
                let (sql, mut params) = match &migration.checksum {
                    Some(checksum) => ("($1, $2, $3)", vec![checksum.clone()]),
                    None => ("($1, $2, NULL)", Vec::new()),
                };
                params.splice(0..0, [migration.name.clone(), batch.to_string()]);
                self.statement(
                    &format!("INSERT INTO {} (migration, batch, checksum) VALUES {sql}", self.table),
                    &params,
                )
                .await
            };
            self.run_body(migration, migration.up.as_ref(), record).await?;
            ran.push(migration.name.clone());
        }
        Ok(ran)
    }

    /// Reverts `applied`, newest first.
    async fn revert(&self, applied: Vec<Applied>) -> Result<Vec<String>> {
        let migrations = self.migrator.migrations();
        let mut reverted = Vec::new();
        for applied in applied.into_iter().rev() {
            let Some(migration) = migrations.iter().find(|m| m.name == applied.name) else {
                return Err(Error::Irreversible {
                    migration: applied.name,
                    why: "it is no longer declared",
                });
            };
            let Some(down) = &migration.down else {
                return Err(Error::Irreversible {
                    migration: applied.name,
                    why: "it has no `down`",
                });
            };
            let forget = async || {
                self.statement(
                    &format!("DELETE FROM {} WHERE migration = $1", self.table),
                    std::slice::from_ref(&migration.name),
                )
                .await
            };
            self.run_body(migration, Some(down), forget).await?;
            reverted.push(applied.name);
        }
        Ok(reverted)
    }

    /// Runs one direction of `migration`, then `record` its effect on the migrations table: in
    /// one transaction for a transaction body, and after it succeeds otherwise. On SQLite, every
    /// body runs in a savepoint of the run's transaction.
    async fn run_body(
        &self,
        migration: &Migration,
        body: Option<&Body>,
        record: impl AsyncFnOnce() -> Result<()>,
    ) -> Result<()> {
        let failed = |source: Error| Error::MigrationFailed {
            migration: migration.name.clone(),
            source: Box::new(source),
        };
        let level = match (body, self.dialect) {
            (Some(Body::Connection(_)), dialect) if dialect != Dialect::Sqlite => None,
            _ => Some(self.shared.begin_level().await?),
        };
        let apply = async |tx: Option<&mut Transaction<'_>>| -> Result<()> {
            match (body, tx) {
                (Some(Body::Transaction(body)), Some(tx)) => body(tx).await,
                (Some(Body::Connection(body)), _) => body(&self.connection).await,
                (None, _) => Ok(()),
                (Some(Body::Transaction(_)), None) => unreachable!("a transaction body gets a level"),
            }
        };
        match level {
            Some(level) => {
                transaction::run(level, async |tx| {
                    apply(Some(tx)).await.map_err(failed)?;
                    record().await
                })
                .await
            }
            None => {
                apply(None).await.map_err(failed)?;
                record().await
            }
        }
    }
}

async fn read_applied(conn: &mut AnyConnection, dialect: Dialect, table: &str) -> Result<Vec<Applied>> {
    let rows = inspect::query(
        conn,
        dialect,
        &format!("SELECT migration, batch, checksum FROM {table} ORDER BY id"),
        &[],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Applied {
                name: inspect::text(row, "migration")?,
                batch: inspect::get_i64(row, "batch")?,
                checksum: inspect::optional_text(row, "checksum")?,
            })
        })
        .collect()
}

/// Where each migration stands, declared or applied, in the order of their names.
fn status(migrations: &[&Migration], applied: &[Applied]) -> Vec<MigrationStatus> {
    let recorded: HashMap<&str, &Applied> = applied.iter().map(|a| (a.name.as_str(), a)).collect();
    let latest = applied.iter().map(|a| a.name.as_str()).max();
    let mut statuses: Vec<MigrationStatus> = migrations
        .iter()
        .map(|migration| {
            let (state, batch) = match recorded.get(migration.name.as_str()) {
                Some(applied) => {
                    let changed = matches!(
                        (&migration.checksum, &applied.checksum),
                        (Some(now), Some(then)) if now != then
                    );
                    let state = if changed {
                        MigrationState::Changed
                    } else {
                        MigrationState::Applied
                    };
                    (state, Some(applied.batch))
                }
                None if latest.is_some_and(|latest| migration.name.as_str() < latest) => {
                    (MigrationState::OutOfOrder, None)
                }
                None => (MigrationState::Pending, None),
            };
            MigrationStatus {
                name: migration.name.clone(),
                state,
                batch,
            }
        })
        .collect();
    for applied in applied {
        if !migrations.iter().any(|m| m.name == applied.name) {
            statuses.push(MigrationStatus {
                name: applied.name.clone(),
                state: MigrationState::Missing,
                batch: Some(applied.batch),
            });
        }
    }
    statuses.sort_by(|a, b| a.name.cmp(&b.name));
    statuses
}

/// The table name `table`, maybe qualified by its schema, quoted for `dialect`.
fn quoted_table(table: &str, dialect: Dialect) -> String {
    let table = parse_table(table);
    let mut sql = String::new();
    if let Some(schema) = &table.schema {
        push_ident(&mut sql, schema, dialect);
        sql.push('.');
    }
    push_ident(&mut sql, &table.name, dialect);
    sql
}

/// The integer column `flag` of the first row, as a `bool`.
fn get_flag(rows: &[AnyRow]) -> Result<bool> {
    match rows.first() {
        Some(row) => Ok(!Any::is_null(row, "flag")? && inspect::get_i64(row, "flag")? != 0),
        None => Ok(false),
    }
}
