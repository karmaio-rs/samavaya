//! The public function-like macros. Each is a `macro_rules!` wrapper that passes `$crate` to
//! its procedural macro, so the expansion names samavaya however the caller reaches it: as
//! `samavaya`, under another name in `Cargo.toml`, or through a crate that re-exports it
//! (decision 0019). They are exported under hidden names and re-exported where they're
//! documented.

/// Raw SQL with captured values, run like a [`db::table`] query.
///
/// Write the SQL as usual and put Rust variables in braces. Each capture is bound as a
/// parameter, so a value can never inject SQL, and the placeholders (`$1` or `?`) are written for
/// the backend the query runs on.
///
/// ```rust,ignore
/// use samavaya::db;
///
/// let user: Option<(i64, String)> = db::query!("SELECT id, name FROM users WHERE id = {id}")
///     .first()
///     .await?;
///
/// let roles = ["admin", "editor"];
/// let count = db::query!("SELECT COUNT(*) FROM users WHERE role IN ({...roles})")
///     .value::<i64>()
///     .await?;
///
/// db::query!(tx, "UPDATE users SET votes = votes + 1 WHERE id = {user.id}")
///     .execute()
///     .await?;
/// ```
///
/// - `{name}` and `{name.field}` bind a variable or a field. They are borrowed and cloned into
///   the query; compute anything else (a method call, arithmetic) into a variable first. Strings
///   are bound untyped, so Postgres infers their type: they work against enum, `citext` and
///   date columns. Where nothing gives one a type, cast it: `concat('%', {search}::text, '%')`.
///   `None` binds `NULL`.
/// - `{...list}` binds each item of a `Vec`, array or slice, separated by commas. An empty list
///   is an error when the query runs.
/// - `{...rows(a, b)}` writes `(a, b), (a, b), ..` for each item's fields, for inserting many
///   rows: `INSERT INTO users (name, email) VALUES {...users(name, email)}`.
/// - `{{` and `}}` are literal braces. Inside quoted strings, quoted identifiers, dollar-quoted
///   strings and comments, braces are copied as written.
///
/// An optional first argument picks where the query runs, as [`on`] would: a connection,
/// transaction or pool. Otherwise it runs on the default connection and joins a transaction its
/// scope has open on it.
///
/// It returns a [`RawQuery`], run with the same methods as a `db::table` query: `get`, `first`,
/// `sole`, `value`, `pluck`, `rows`, `cursor`, `execute`, and `unprepared` for several
/// statements without captures. The SQL isn't checked against the schema when compiling.
///
/// [`db::table`]: crate::db::table
/// [`on`]: crate::db::RawQuery::on
/// [`RawQuery`]: crate::db::RawQuery
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_query {
    ($($tokens:tt)*) => {
        $crate::__macros::query!($crate; $($tokens)*)
    };
}

/// A raw SQL expression with captured values, for use inside a `db::table` query.
///
/// It takes the same captures as [`query!`](crate::db::query!), and is an expression, or a condition when passed
/// to `filter`, `having` or a join:
///
/// ```rust,ignore
/// use samavaya::db::{self, col};
///
/// let ranked = db::table("players")
///     .select((col("name"), db::raw!("score * {multiplier}").alias("rank")))
///     .filter(db::raw!("score > {minimum}"))
///     .get::<(String, f64)>()
///     .await?;
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_raw {
    ($($tokens:tt)*) => {
        $crate::__macros::raw!($crate; $($tokens)*)
    };
}

/// Inserts a model and returns it as stored: `create!(Post { title, user_id: 1 }).await?`.
///
/// Fields are set by name, as in a struct literal; `title` alone is short for `title: title`. A
/// `belongs_to` field takes the parent (`user: &user`), which sets its foreign key. A required
/// column left out fails to compile, unless the fields end with `..` or fill from a struct
/// (`..input`), which checks when the insert runs. Through a relation, `create!(post.comments()
/// { body })` also sets the foreign key. A struct literal in a relation field creates the related
/// model as well, `user: User { name }` or `comments: [Comment { body }]`, so a struct written to
/// a column goes in parentheses. A list, `create!([Post { title: "One" }, Post { title: "Two"
/// }])`, creates each in one transaction and returns them in order. See
/// [`model`](crate::model) for the rules.
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_create {
    ($($tokens:tt)*) => {
        $crate::__macros::create!($crate; $($tokens)*)
    };
}

/// Updates a model, writing only the columns that change: `update!(post { title, views += 1
/// }).await?`.
///
/// `field += n` and `field -= n` write `col = col + n`. On a model query, `update!(Post::query()
/// .filter(..) { published: true })` updates every matching row in one statement, without hooks
/// or events. See [`model`](crate::model) for the rules.
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_update {
    ($($tokens:tt)*) => {
        $crate::__macros::update!($crate; $($tokens)*)
    };
}

/// Embeds the migrations in a directory, relative to the crate's `Cargo.toml`, and returns a
/// [`Migrator`](crate::migrate::Migrator) for them: `migrations!("migrations")`.
///
/// Each `.rs` file directly inside the directory is a migration named after the file. It defines
/// `pub async fn up` and optionally `pub async fn down`, each taking `&mut Transaction<'_>` or
/// `&Connection` and returning `samavaya::Result<()>`. Each migration's checksum is a hash of its
/// tokens, so formatting, comments, trailing commas and the order of imports don't change it.
#[cfg(feature = "migrate")]
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_migrations {
    ($($tokens:tt)*) => {
        $crate::__macros::migrations!($crate; $($tokens)*)
    };
}
