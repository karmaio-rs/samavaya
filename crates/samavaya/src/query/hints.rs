//! MySQL's index hints, on MySQL, MariaDB and `Any`.

use super::Builder;
use crate::backend::IndexHints;
use crate::sql::ast::{IndexHint, IndexHintKind, Name};

impl<M, DB: IndexHints> Builder<M, DB> {
    fn index_hint<'a>(mut self, kind: IndexHintKind, names: impl IntoIterator<Item = &'a str>) -> Self {
        let names = names.into_iter().map(|name| Name::from(name.to_owned())).collect();
        IndexHint::add(&mut self.select.index_hints, kind, names);
        self
    }

    /// Tells MySQL to choose among the named indexes of the query's table only (`USE INDEX`),
    /// unless a table scan is cheaper. `PRIMARY` names the primary key.
    ///
    /// Hints apply to the query's own table, in reads and updates: not to joined tables, eager
    /// loads or relation queries, and not to deletes, where MySQL rejects them. Calls add to
    /// each other, except that `use_index` and `force_index` replace each other's indexes, since
    /// MySQL rejects both on one table; an empty list adds nothing. An index that doesn't exist
    /// fails the query. On `Any`, other databases leave hints out, since they never change
    /// results.
    ///
    /// ```
    /// # async fn example() -> samavaya::Result<()> {
    /// let posts: Vec<(i64,)> = samavaya::db::table("posts")
    ///     .select(["id"])
    ///     .use_index(["posts_user_id_index"])
    ///     .ignore_index(["posts_created_at_index"])
    ///     .get()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn use_index<'a>(self, names: impl IntoIterator<Item = &'a str>) -> Self {
        self.index_hint(IndexHintKind::Use, names)
    }

    /// Tells MySQL to use one of the named indexes of the query's table (`FORCE INDEX`), and to
    /// scan the table only when none of them can find the rows. Applies as
    /// [`use_index`](Self::use_index) does.
    #[must_use]
    pub fn force_index<'a>(self, names: impl IntoIterator<Item = &'a str>) -> Self {
        self.index_hint(IndexHintKind::Force, names)
    }

    /// Tells MySQL not to use the named indexes of the query's table (`IGNORE INDEX`). Applies
    /// as [`use_index`](Self::use_index) does.
    #[must_use]
    pub fn ignore_index<'a>(self, names: impl IntoIterator<Item = &'a str>) -> Self {
        self.index_hint(IndexHintKind::Ignore, names)
    }
}
