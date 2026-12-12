//! Full-text search (decision 0008): Postgres's text search and MySQL's `MATCH .. AGAINST`.

use samavaya_db::any::Any;

use super::expr::{Condition, Expr, IntoColumn, IntoCondition};
use crate::backend::FullText;
use crate::sql::Value;
use crate::sql::ast::{self, SearchMode, TextSearch};

/// A full-text search of columns for terms: a condition to filter on, and a
/// [`relevance`](Self::relevance) score to select or order by. [`db::search`](search) starts
/// one.
#[must_use = "a search does nothing until a query uses it"]
pub struct Search<DB: FullText = Any>(TextSearch<Value<DB>>);

/// Searches `columns` for the words of `terms`:
/// `query.filter(db::search([Post::title, Post::body], "rust async"))`.
///
/// On Postgres the columns' text (joined by spaces when there are several) is matched with
/// `to_tsvector('english', ..) @@ plainto_tsquery('english', terms)`, which stems words; an
/// expression index on the same `to_tsvector(..)` makes it fast. On MySQL and MariaDB it is
/// `MATCH (columns) AGAINST (terms)`, which needs a `FULLTEXT` index on exactly those columns.
/// The schema builder doesn't create either index yet; create it with raw SQL in a migration,
/// such as `db::query!("CREATE FULLTEXT INDEX posts_search ON posts (title, body)")` or, on
/// Postgres, `CREATE INDEX posts_search ON posts USING GIN (to_tsvector('english', ..))` with the
/// same expression the search writes.
/// SQLite has no full-text search here: a query on `Any` fails there at run time, and one on
/// `Sqlite` doesn't compile.
pub fn search<DB: FullText, C: IntoColumn<DB>>(
    columns: impl IntoIterator<Item = C>,
    terms: impl Into<String>,
) -> Search<DB> {
    Search(TextSearch {
        columns: columns.into_iter().map(|column| column.into_column().0).collect(),
        terms: ast::Expr::Value(DB::text(terms.into())),
        mode: SearchMode::Natural,
        language: None,
    })
}

impl<DB: FullText> Search<DB> {
    /// The search's relevance score as an `f64`, to select or order by (`ts_rank` on Postgres,
    /// the `MATCH` score on MySQL): `order_by(search.relevance().desc())`.
    pub fn relevance(&self) -> Expr<DB> {
        Expr(ast::Expr::Cast(
            Box::new(ast::Expr::SearchRank(Box::new(self.0.clone()))),
            ast::Cast::Double,
        ))
    }

    fn mode(mut self, mode: SearchMode) -> Self {
        self.0.mode = mode;
        self
    }
}

impl<DB: FullText> Clone for Search<DB> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<DB: FullText> std::fmt::Debug for Search<DB> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Search").field(&self.0).finish()
    }
}

impl<DB: FullText> IntoCondition<DB> for Search<DB> {
    fn into_condition(self) -> Condition<DB> {
        Condition(ast::Condition::Search(Box::new(self.0)))
    }
}

/// A backend with Postgres's full-text search options: Postgres, and `Any`, where other
/// backends fail at run time.
pub trait PostgresSearch: FullText {}

impl PostgresSearch for Any {}

#[cfg(feature = "postgres")]
impl PostgresSearch for samavaya_db::postgres::Postgres {}

/// A backend with MySQL's full-text search options: MySQL and MariaDB, and `Any`, where other
/// backends fail at run time.
pub trait MySqlSearch: FullText {}

impl MySqlSearch for Any {}

#[cfg(feature = "mysql")]
impl MySqlSearch for samavaya_db::mysql::MySql {}

impl<DB: PostgresSearch> Search<DB> {
    /// Reads the terms as a search engine would (`websearch_to_tsquery`): quotes for a phrase,
    /// `or`, and `-` to exclude a word. Postgres only.
    pub fn websearch(self) -> Self {
        self.mode(SearchMode::Websearch)
    }

    /// Matches the words next to each other, in order (`phraseto_tsquery`). Postgres only.
    pub fn phrase(self) -> Self {
        self.mode(SearchMode::Phrase)
    }

    /// The text search configuration, such as `simple` or `german`; `english` unless set.
    /// Postgres only.
    pub fn language(mut self, language: &str) -> Self {
        self.0.language = Some(language.to_owned().into());
        self
    }
}

impl<DB: MySqlSearch> Search<DB> {
    /// Boolean mode: `+` before a required word, `-` before an excluded one, `*` after a prefix.
    /// Input that isn't valid boolean syntax, such as `C++`, is a syntax error, so use it for
    /// terms the application writes. MySQL and MariaDB only.
    pub fn boolean(self) -> Self {
        self.mode(SearchMode::Boolean)
    }

    /// Widens the search with words from its best matches (`WITH QUERY EXPANSION`). MySQL and
    /// MariaDB only.
    pub fn expanded(self) -> Self {
        self.mode(SearchMode::Expanded)
    }
}
