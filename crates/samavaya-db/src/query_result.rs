//! The result of a statement that returns no rows.

/// What a statement reports when it finishes: the rows it changed and, where the backend reports
/// one, the key its last insert generated.
///
/// Each backend's result type has the same methods inherently; this trait lets code that is
/// generic over the backend read them.
pub trait QueryResult: 'static + Sized + Default + Extend<Self> {
    /// The number of rows the statement changed.
    fn rows_affected(&self) -> u64;

    /// The key the last `INSERT` generated, as the backend reports it: MySQL's
    /// `LAST_INSERT_ID()` (`None` when it is 0) and SQLite's last insert row id. Postgres reports
    /// none; use `RETURNING` there.
    fn last_insert_id(&self) -> Option<i64>;
}
