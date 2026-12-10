//! Postgres-only query features (decision 0008): `DISTINCT ON`, lock strengths, and array
//! columns. They exist only on queries narrowed to Postgres, or on models declared with
//! `#[model(db = Postgres)]`, so using them elsewhere fails to compile.

use samavaya_db::postgres::Postgres;
use samavaya_db::{Encode, Type};

use super::Builder;
use super::expr::{Condition, IntoColumn};
use super::typed::Column;
use crate::sql::Value;
use crate::sql::ast::{self, Distinct, Lock, LockMode, LockWait, Raw, RawPart};

impl<M> Builder<M, Postgres> {
    /// Keeps the first row of each group of rows equal in `columns` (`DISTINCT ON`): with an
    /// `order_by` starting with the same columns, the first row by the rest of the order.
    ///
    /// ```rust,ignore
    /// // Each user's latest post.
    /// Post::query()
    ///     .distinct_on([Post::user_id])
    ///     .order_by(Post::user_id)
    ///     .order_by(Post::created_at.desc())
    /// ```
    ///
    /// Only queries on Postgres have it; narrow an `Any` query first:
    ///
    /// ```compile_fail
    /// let query = samavaya::db::table("posts").distinct_on(["user_id"]);
    /// ```
    ///
    /// ```
    /// # use samavaya::driver::postgres::Postgres;
    /// let query = samavaya::db::table("posts").narrow::<Postgres>().distinct_on(["user_id"]);
    /// ```
    pub fn distinct_on<C: IntoColumn<Postgres>>(mut self, columns: impl IntoIterator<Item = C>) -> Self {
        self.select.distinct = Distinct::On(columns.into_iter().map(|c| c.into_column().0).collect());
        self
    }

    fn lock_mode(mut self, mode: LockMode) -> Self {
        match &mut self.select.lock {
            Some(lock) => lock.mode = mode,
            None => {
                self.select.lock = Some(Lock {
                    mode,
                    wait: LockWait::Wait,
                    of: Vec::new(),
                });
            }
        }
        self
    }

    /// Locks the selected rows against deletes and key changes until the transaction ends
    /// (`FOR NO KEY UPDATE`): weaker than `lock_for_update`, so rows referencing them can still
    /// be inserted.
    pub fn lock_for_no_key_update(self) -> Self {
        self.lock_mode(LockMode::NoKeyUpdate)
    }

    /// Locks the selected rows against deletes and key changes by others (`FOR KEY SHARE`):
    /// the weakest lock, which other updates of non-key columns don't wait for.
    pub fn lock_for_key_share(self) -> Self {
        self.lock_mode(LockMode::KeyShare)
    }

    /// Locks only the rows of these tables (`FOR UPDATE OF ..`), in a query that joins others.
    /// Without a lock set before, the lock is `FOR UPDATE`.
    pub fn lock_of<'a>(mut self, tables: impl IntoIterator<Item = &'a str>) -> Self {
        let of: Vec<ast::Name> = tables.into_iter().map(|table| table.to_owned().into()).collect();
        match &mut self.select.lock {
            Some(lock) => lock.of = of,
            None => {
                self.select.lock = Some(Lock {
                    mode: LockMode::Update,
                    wait: LockWait::Wait,
                    of,
                });
            }
        }
        self
    }
}

/// `column op $1`, for array operators.
fn array_condition<T>(column: ast::Expr<Value<Postgres>>, op: &'static str, value: T) -> Condition<Postgres>
where
    T: Encode<Postgres> + Type<Postgres> + 'static,
{
    Condition(ast::Condition::Expr(ast::Expr::Raw(Raw {
        parts: vec![
            RawPart::Expr(Box::new(column)),
            RawPart::Sql(op.into()),
            RawPart::Value(Value::new(value)),
        ],
    })))
}

/// Postgres array columns: `Vec<T>` or `Option<Vec<T>>` fields of a Postgres model or table.
macro_rules! arrays {
    ($($array:ty),*) => {$(
        impl<M, T> Column<M, $array>
        where
            Vec<T>: Encode<Postgres> + Type<Postgres> + 'static,
        {
            /// The array holds every one of `values` (`@>`).
            pub fn contains(self, values: impl IntoIterator<Item = impl Into<T>>) -> Condition<Postgres> {
                let values: Vec<T> = values.into_iter().map(Into::into).collect();
                array_condition(self.expr::<Postgres>().0, " @> ", values)
            }

            /// Every element of the array is one of `values` (`<@`).
            pub fn contained_by(self, values: impl IntoIterator<Item = impl Into<T>>) -> Condition<Postgres> {
                let values: Vec<T> = values.into_iter().map(Into::into).collect();
                array_condition(self.expr::<Postgres>().0, " <@ ", values)
            }

            /// The array and `values` have an element in common (`&&`).
            pub fn overlaps(self, values: impl IntoIterator<Item = impl Into<T>>) -> Condition<Postgres> {
                let values: Vec<T> = values.into_iter().map(Into::into).collect();
                array_condition(self.expr::<Postgres>().0, " && ", values)
            }

            /// The array holds `value` (`value = ANY(column)`).
            pub fn includes(self, value: impl Into<T>) -> Condition<Postgres>
            where
                T: Encode<Postgres> + Type<Postgres> + 'static,
            {
                Condition(ast::Condition::Expr(ast::Expr::Raw(Raw {
                    parts: vec![
                        RawPart::Value(Value::new(value.into())),
                        RawPart::Sql(" = ANY(".into()),
                        RawPart::Expr(Box::new(self.expr::<Postgres>().0)),
                        RawPart::Sql(")".into()),
                    ],
                })))
            }
        }
    )*};
}

arrays!(Vec<T>, Option<Vec<T>>);
