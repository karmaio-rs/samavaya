//! Schema dumps, made and loaded with each database's own command-line tools
//! (decision 0015): `pg_dump` and `psql`; `mysqldump` and `mysql`, or MariaDB's `mariadb-dump`
//! and `mariadb`; and `sqlite3`, which only makes them, since SQLite loads them through the
//! migrator's own connection.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;

use karmaio::process::Command;
use samavaya_db::any::AnyPool;

use super::Run;
use crate::db::Connection;
use crate::error::{Error, Result};

/// Writes a dump of the database `connection` reaches to `path`: its schema, then the rows of
/// the migrations table `table`, if it has one.
pub(super) async fn dump(connection: &Connection, table: &str, path: &Path) -> Result<()> {
    let rows = crate::schema::on(connection).has_table(table).await?;
    let table = rows.then_some(table);
    let pool = connection.pool();
    let sql = dump_sql(pool, connection, table).await?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| file_error(path, &e))?;
    }
    std::fs::write(path, sql).map_err(|e| file_error(path, &e))
}

#[allow(unused_variables, reason = "which arguments a backend uses depends on the features")]
async fn dump_sql(pool: &AnyPool, connection: &Connection, table: Option<&str>) -> Result<Vec<u8>> {
    #[cfg(feature = "postgres")]
    if let Some(pool) = pool.as_postgres() {
        return postgres::dump(&pool.connect_options(), connection, table).await;
    }
    #[cfg(feature = "mysql")]
    if let Some(pool) = pool.as_mysql() {
        return mysql::dump(&pool.connect_options(), table).await;
    }
    #[cfg(feature = "sqlite")]
    if let Some(pool) = pool.as_sqlite() {
        return sqlite::dump(&pool.connect_options(), table).await;
    }
    Err(Error::Schema("this database has no schema dumps".into()))
}

/// Loads the dump at `path` into the database the run is on.
#[allow(unused_variables, reason = "which arguments a backend uses depends on the features")]
pub(super) async fn load(run: &Run<'_>, path: &Path) -> Result<()> {
    let pool = run.connection.pool();
    #[cfg(feature = "postgres")]
    if let Some(pool) = pool.as_postgres() {
        return postgres::load(&pool.connect_options(), path).await;
    }
    #[cfg(feature = "mysql")]
    if let Some(pool) = pool.as_mysql() {
        return mysql::load(&pool.connect_options(), path).await;
    }
    #[cfg(feature = "sqlite")]
    if pool.as_sqlite().is_some() {
        // In the run's transaction, so a failure leaves nothing behind.
        let sql = std::fs::read_to_string(path).map_err(|e| file_error(path, &e))?;
        let mut conn = run.shared.lock().await?;
        use crate::backend::sealed::Sealed;
        let name = Some(run.shared.shared_name());
        crate::db::listener::on_connection(
            name,
            std::pin::pin!(samavaya_db::any::Any::execute_unprepared(&mut conn, sql)),
        )
        .await?;
        return Ok(());
    }
    Err(Error::Schema("this database has no schema dumps".into()))
}

fn file_error(path: &Path, error: &std::io::Error) -> Error {
    Error::Schema(format!("schema file `{}`: {error}", path.display()))
}

/// A command-line tool to run, under the first of its names that is installed.
struct Tool {
    programs: &'static [&'static str],
    args: Vec<OsString>,
    envs: Vec<(&'static str, OsString)>,
    stdin: Option<std::fs::File>,
}

impl Tool {
    fn new(programs: &'static [&'static str]) -> Self {
        Self {
            programs,
            args: Vec::new(),
            envs: Vec::new(),
            stdin: None,
        }
    }

    fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    fn args<I: IntoIterator<Item = S>, S: Into<OsString>>(&mut self, args: I) -> &mut Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    #[cfg(feature = "postgres")]
    fn env(&mut self, key: &'static str, value: impl Into<OsString>) -> &mut Self {
        self.envs.push((key, value.into()));
        self
    }

    /// Runs the tool, returning what it wrote to stdout.
    ///
    /// # Errors
    ///
    /// Returns an error if none of its names is installed, or it fails, with what it wrote to
    /// stderr.
    async fn run(&mut self) -> Result<Vec<u8>> {
        for program in self.programs {
            let mut command = Command::new(program);
            command.args(&self.args);
            for (key, value) in &self.envs {
                command.env(key, value);
            }
            if let Some(file) = &self.stdin {
                let file = file
                    .try_clone()
                    .map_err(|e| Error::Schema(format!("couldn't run `{program}`: {e}")))?;
                command.stdin(Stdio::from(file));
            }
            let output = match command.output().await {
                Ok(output) => output,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::Schema(format!("couldn't run `{program}`: {e}"))),
            };
            if !output.status.success() {
                return Err(Error::Schema(format!(
                    "`{program}` failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            return Ok(output.stdout);
        }
        Err(Error::Schema(format!(
            "schema dumps need `{}`, which isn't installed or isn't on PATH",
            self.programs.join("` or `")
        )))
    }
}

#[cfg(feature = "postgres")]
mod postgres {
    use std::path::Path;

    use samavaya_db::postgres::{PgConnectOptions, PgSslMode};

    use super::Tool;
    use crate::backend::Dialect;
    use crate::db::Connection;
    use crate::error::Result;
    use crate::schema::inspect;

    /// Passes the connection's settings through libpq's environment variables, so nothing needs
    /// quoting and the password stays off the command line.
    fn tool(programs: &'static [&'static str], options: &PgConnectOptions) -> Tool {
        let mut tool = Tool::new(programs);
        match options.get_socket() {
            Some(socket) => tool.env("PGHOST", socket),
            None => tool.env("PGHOST", options.get_host()),
        };
        tool.env("PGPORT", options.get_port().to_string())
            .env("PGUSER", options.get_username());
        if let Some(database) = options.get_database() {
            tool.env("PGDATABASE", database);
        }
        if let Some(password) = options.get_password() {
            tool.env("PGPASSWORD", password);
        }
        if let Some(settings) = options.get_options() {
            tool.env("PGOPTIONS", settings);
        }
        tool.env(
            "PGSSLMODE",
            match options.get_ssl_mode() {
                PgSslMode::Disable => "disable",
                PgSslMode::Allow => "allow",
                PgSslMode::Prefer => "prefer",
                PgSslMode::Require => "require",
                PgSslMode::VerifyCa => "verify-ca",
                PgSslMode::VerifyFull => "verify-full",
            },
        );
        tool
    }

    /// The whole database's schema, then the migrations table's rows.
    pub(super) async fn dump(
        options: &PgConnectOptions,
        connection: &Connection,
        table: Option<&str>,
    ) -> Result<Vec<u8>> {
        let mut sql = tool(&["pg_dump"], options)
            .args(["--schema-only", "--no-owner", "--no-privileges"])
            .run()
            .await?;
        if let Some(table) = table {
            // `pg_dump` finds tables outside the search path, so this names the schema.
            let mut conn = connection.pool().acquire().await?;
            let rows = inspect::query(
                &mut conn,
                Dialect::Postgres,
                "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname) AS name \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.oid = to_regclass($1)",
                &[quoted(table)],
            )
            .await?;
            if let Some(row) = rows.first() {
                let name = inspect::text(row, "name")?;
                let rows = tool(&["pg_dump"], options)
                    .args(["--data-only", "--inserts", "--no-owner", "--no-privileges"])
                    .arg(format!("--table={name}"))
                    .run()
                    .await?;
                sql.extend(rows);
            }
        }
        Ok(sql)
    }

    /// `migrations` or `schema.migrations`, quoted for `to_regclass`.
    fn quoted(table: &str) -> String {
        table
            .split('.')
            .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Loads the dump in one transaction, stopping at the first error.
    pub(super) async fn load(options: &PgConnectOptions, path: &Path) -> Result<()> {
        tool(&["psql"], options)
            .args([
                "--quiet",
                "--no-psqlrc",
                "--single-transaction",
                "--set=ON_ERROR_STOP=1",
            ])
            .arg({
                let mut arg = std::ffi::OsString::from("--file=");
                arg.push(path);
                arg
            })
            .run()
            .await
            .map(drop)
    }
}

#[cfg(feature = "mysql")]
mod mysql {
    use std::fs::File;
    use std::path::{Path, PathBuf};

    use samavaya_db::mysql::MySqlConnectOptions;

    use super::Tool;
    use crate::error::{Error, Result};
    use crate::query::parse_table;

    const DUMP: &[&str] = &["mysqldump", "mariadb-dump"];
    const CLIENT: &[&str] = &["mysql", "mariadb"];

    /// An option file holding the password, readable only by its owner and removed when dropped,
    /// so the password stays off the command line.
    struct PasswordFile(PathBuf);

    impl PasswordFile {
        fn new(password: &str) -> Result<Self> {
            use std::io::Write;
            use std::sync::atomic::{AtomicU64, Ordering};

            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "samavaya-{}-{}.cnf",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let error = |e: std::io::Error| Error::Schema(format!("couldn't write `{}`: {e}", path.display()));
            let mut file = options.open(&path).map_err(error)?;
            // Option files take `\\` escapes, and quotes around a value that has none of them.
            let escaped = password.replace('\\', "\\\\");
            let value = if !escaped.contains('"') {
                format!("\"{escaped}\"")
            } else if !escaped.contains('\'') {
                format!("'{escaped}'")
            } else {
                escaped
            };
            // Removed if writing fails.
            let written = writeln!(file, "[client]\npassword={value}").map_err(error);
            let file = Self(path);
            written?;
            Ok(file)
        }
    }

    impl Drop for PasswordFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// The tool, connected as the pool's connections are. Keep the password file until it runs.
    fn tool(programs: &'static [&'static str], options: &MySqlConnectOptions) -> Result<(Tool, Option<PasswordFile>)> {
        let mut tool = Tool::new(programs);
        let password = options.get_password().map(PasswordFile::new).transpose()?;
        if let Some(file) = &password {
            // It must come first.
            let mut arg = std::ffi::OsString::from("--defaults-extra-file=");
            arg.push(&file.0);
            tool.arg(arg);
        }
        tool.arg(format!("--user={}", options.get_username()));
        match options.get_socket() {
            Some(socket) => {
                let mut arg = std::ffi::OsString::from("--socket=");
                arg.push(socket);
                tool.args([std::ffi::OsString::from("--protocol=SOCKET"), arg]);
            }
            None => {
                tool.args([
                    "--protocol=TCP".to_owned(),
                    format!("--host={}", options.get_host()),
                    format!("--port={}", options.get_port()),
                ]);
            }
        }
        Ok((tool, password))
    }

    /// The database to dump, and the migrations table's own name in it.
    fn database(options: &MySqlConnectOptions, table: Option<&str>) -> Result<String> {
        table
            .and_then(|table| parse_table(table).schema.map(|schema| schema.to_string()))
            .or_else(|| options.get_database().map(str::to_owned))
            .ok_or_else(|| Error::Schema("schema dumps need a database to be selected".into()))
    }

    /// MySQL's own `mysqldump` takes options MariaDB's doesn't, which keep it from reading
    /// column statistics MariaDB lacks, and from writing GTID settings.
    async fn mysql_options() -> Result<&'static [&'static str]> {
        let version = Tool::new(DUMP).arg("--version").run().await?;
        Ok(if String::from_utf8_lossy(&version).contains("MariaDB") {
            &[]
        } else {
            &["--column-statistics=0", "--set-gtid-purged=OFF"]
        })
    }

    /// The database's schema, routines and triggers, then the migrations table's rows.
    pub(super) async fn dump(options: &MySqlConnectOptions, table: Option<&str>) -> Result<Vec<u8>> {
        let database = database(options, table)?;
        let extra = mysql_options().await?;

        let (mut schema, _password) = tool(DUMP, options)?;
        let schema = schema
            .args([
                "--no-data",
                "--skip-add-drop-table",
                "--skip-add-locks",
                "--skip-comments",
                "--skip-set-charset",
                "--tz-utc",
                "--routines",
                "--no-tablespaces",
            ])
            .args(extra)
            .arg(&database)
            .run()
            .await?;
        let mut sql = strip_auto_increment(&String::from_utf8_lossy(&schema)).into_bytes();

        if let Some(table) = table {
            let (mut rows, _password) = tool(DUMP, options)?;
            let rows = rows
                .args([
                    "--no-create-info",
                    "--skip-extended-insert",
                    "--skip-routines",
                    "--skip-triggers",
                    "--compact",
                    "--complete-insert",
                    "--no-tablespaces",
                ])
                .args(extra)
                .arg(&database)
                .arg(parse_table(table).name.to_string())
                .run()
                .await?;
            sql.extend(rows);
        }
        Ok(sql)
    }

    /// Leaves out each table's next `AUTO_INCREMENT` value, which belongs to its rows.
    fn strip_auto_increment(sql: &str) -> String {
        const OPTION: &str = " AUTO_INCREMENT=";
        let mut out = String::with_capacity(sql.len());
        let mut rest = sql;
        while let Some(at) = rest.find(OPTION) {
            let digits = rest[at + OPTION.len()..].bytes().take_while(u8::is_ascii_digit).count();
            out.push_str(&rest[..at]);
            if digits == 0 {
                out.push_str(OPTION);
            }
            rest = &rest[at + OPTION.len() + digits..];
        }
        out.push_str(rest);
        out
    }

    /// Loads the dump, stopping at the first error. MySQL commits each statement that changes
    /// the schema, so the statements before a failure stay.
    pub(super) async fn load(options: &MySqlConnectOptions, path: &Path) -> Result<()> {
        let database = database(options, None)?;
        let file = File::open(path).map_err(|e| super::file_error(path, &e))?;
        let (mut tool, _password) = tool(CLIENT, options)?;
        tool.arg(format!("--database={database}"));
        tool.stdin = Some(file);
        tool.run().await.map(drop)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn strips_auto_increment_values_only() {
            assert_eq!(
                super::strip_auto_increment(
                    ") ENGINE=InnoDB AUTO_INCREMENT=42 DEFAULT CHARSET=utf8mb4;\n`id` int NOT NULL AUTO_INCREMENT,"
                ),
                ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;\n`id` int NOT NULL AUTO_INCREMENT,"
            );
        }
    }
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use samavaya_db::sqlite::SqliteConnectOptions;

    use super::Tool;
    use crate::error::{Error, Result};

    /// The schema as SQLite stores it, then the migrations table's rows.
    pub(super) async fn dump(options: &SqliteConnectOptions, table: Option<&str>) -> Result<Vec<u8>> {
        if options.is_in_memory() {
            return Err(Error::Schema("an in-memory SQLite database can't be dumped".into()));
        }
        let file = options.get_filename();
        let schema = Tool::new(&["sqlite3"])
            .args(["-readonly", "-batch"])
            .arg(file)
            .arg(".schema")
            .run()
            .await?;
        // SQLite makes its own tables, such as `sqlite_sequence`, and refuses to have them made.
        let mut sql: String = String::from_utf8_lossy(&schema)
            .lines()
            .filter(|line| !line.starts_with("CREATE TABLE sqlite_"))
            .flat_map(|line| [line, "\n"])
            .collect();

        if let Some(table) = table {
            let rows = Tool::new(&["sqlite3"])
                .args(["-readonly", "-batch"])
                .arg(file)
                .arg(format!(".dump '{}'", table.replace('\'', "''")))
                .run()
                .await?;
            // Only the rows: `.dump` also writes the table, a transaction and `sqlite_sequence`,
            // which inserting the rows sets again.
            for line in String::from_utf8_lossy(&rows).lines() {
                if line.starts_with("INSERT INTO ")
                    && !line.starts_with("INSERT INTO sqlite_")
                    && !line.starts_with("INSERT INTO \"sqlite_")
                {
                    sql.push_str(line);
                    sql.push('\n');
                }
            }
        }
        Ok(sql.into_bytes())
    }
}
