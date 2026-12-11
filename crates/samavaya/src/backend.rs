//! The backends the ORM runs on, and the SQL dialects they speak.

use std::fmt;

use samavaya_db::Database;
use samavaya_db::error::BoxDynError;

/// The SQL syntax a connection speaks.
///
/// MySQL and MariaDB share a driver but differ in places the compiler cares about, such as
/// `RETURNING`, shared locks and JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Dialect {
    /// PostgreSQL.
    Postgres,
    /// MySQL.
    MySql,
    /// MariaDB.
    MariaDb,
    /// SQLite.
    Sqlite,
}

impl Dialect {
    /// Whether this is MySQL or MariaDB.
    pub(crate) fn is_mysql_family(self) -> bool {
        matches!(self, Dialect::MySql | Dialect::MariaDb)
    }
}

impl fmt::Display for Dialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Dialect::Postgres => "PostgreSQL",
            Dialect::MySql => "MySQL",
            Dialect::MariaDb => "MariaDB",
            Dialect::Sqlite => "SQLite",
        })
    }
}

/// A backend the ORM runs queries on: one of the drivers, or the run-time `Any` backend
/// (decision 0008).
///
/// Sealed: samavaya implements it for its four backends.
pub trait Backend: sealed::Sealed {}

/// A backend whose writes can return rows (`RETURNING`): Postgres, SQLite, and `Any`, where
/// MySQL fails at run time (MariaDB returns rows from inserts and deletes, not updates).
///
/// A query on the static `MySql` backend has no returning writes:
///
/// ```compile_fail
/// # use samavaya::driver::mysql::MySql;
/// async fn example(query: samavaya::db::Builder<(), MySql>) -> samavaya::Result<Vec<(i64,)>> {
///     query.delete_returning::<(i64,)>().await
/// }
/// ```
///
/// ```
/// # use samavaya::driver::postgres::Postgres;
/// async fn example(query: samavaya::db::Builder<(), Postgres>) -> samavaya::Result<Vec<(i64,)>> {
///     query.delete_returning::<(i64,)>().await
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't return rows from writes",
    note = "MySQL has no `RETURNING`; MariaDB has it for inserts and deletes, which a query on `Any` can use"
)]
pub trait Returning: Backend {}

/// A backend with full-text search: Postgres, MySQL and MariaDB, and `Any`, where SQLite fails
/// at run time.
///
/// ```compile_fail
/// # use samavaya::driver::sqlite::Sqlite;
/// let search = samavaya::db::search::<Sqlite, _>(["title"], "rust");
/// ```
///
/// Options of one backend's search don't exist on another's:
///
/// ```compile_fail
/// # use samavaya::driver::postgres::Postgres;
/// let search = samavaya::db::search::<Postgres, _>(["title"], "rust").boolean();
/// ```
///
/// ```
/// # use samavaya::driver::postgres::Postgres;
/// let search = samavaya::db::search::<Postgres, _>(["title"], "rust").websearch();
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no full-text search",
    note = "SQLite's full-text search needs FTS5 virtual tables, which samavaya doesn't model"
)]
pub trait FullText: Backend {}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
use {
    crate::sql::Value,
    karmaio::stream::Stream,
    samavaya_db::any::{Any, AnyConnection, AnyPool},
    std::ops::DerefMut,
};

pub(crate) mod sealed {
    use super::*;

    /// What the ORM needs from a backend, kept out of the public API.
    ///
    /// The query methods hide the driver's executor and column-index bounds from generic code.
    #[allow(async_fn_in_trait, reason = "the trait is sealed, and futures are not `Send` anyway")]
    pub trait Sealed: Database {
        /// The dialect `conn` speaks.
        fn dialect(conn: &Self::Connection) -> Dialect;

        /// Empty arguments for a query on `conn`.
        fn arguments(conn: &Self::Connection) -> Self::Arguments;

        /// Binds a string the compiler made, such as a `LIKE` pattern.
        fn bind_text(arguments: &mut Self::Arguments, text: String) -> Result<(), BoxDynError>;

        /// Empty arguments for `dialect`, without a connection.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn arguments_for(dialect: Dialect) -> Self::Arguments;

        /// The backend's pool.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        type Pool: Clone + fmt::Debug;

        /// A connection checked out of [`Self::Pool`].
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        type PoolConnection: DerefMut<Target = Self::Connection>;

        /// The registered pool `pool`, if it connects to this backend.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn pool(pool: &AnyPool) -> Option<Self::Pool>;

        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        async fn acquire(pool: &Self::Pool) -> Result<Self::PoolConnection, samavaya_db::Error>;

        /// The connection inside `conn`, if it is to this backend.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn connection(conn: &mut AnyConnection) -> Option<&mut Self::Connection>;

        /// An integer value, which every backend encodes.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn int(value: i64) -> Value<Self>;

        /// Text bound untyped, so Postgres reads it as the type of where it is used.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn text(value: String) -> Value<Self>;

        /// Converts a value bound for `Any` into one bound for this backend.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn narrow(value: Value<Any>) -> Value<Self>;

        /// `keys` bound as one array, for `= ANY(..)` on Postgres; `None` on backends without
        /// arrays.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn key_array<K: KeyArray>(keys: &[K]) -> Option<Value<Self>>;

        /// The most keys one batched load binds: unlimited when they bind as one array, which
        /// Postgres reads from one parameter.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn key_chunk() -> usize {
            1000
        }

        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        async fn fetch_all(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Vec<Self::Row>, samavaya_db::Error>;

        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        async fn fetch_optional(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Option<Self::Row>, samavaya_db::Error>;

        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        async fn execute(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Self::QueryResult, samavaya_db::Error>;

        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn fetch(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> impl Stream<Item = Result<Self::Row, samavaya_db::Error>>;

        /// Runs SQL without preparing it, so it may hold several statements.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        async fn execute_unprepared(conn: &mut Self::Connection, sql: String) -> Result<(), samavaya_db::Error>;

        /// Reads the integer column `name` of `row`.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn get_i64(row: &Self::Row, name: &str) -> Result<i64, samavaya_db::Error>;

        /// Decodes the column `name` of `row`.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn get<T>(row: &Self::Row, name: &str) -> Result<T, samavaya_db::Error>
        where
            T: for<'r> samavaya_db::Decode<'r, Self> + samavaya_db::Type<Self>;

        /// Decodes the column `name` of `row` as text.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn get_text(row: &Self::Row, name: &str) -> Result<String, samavaya_db::Error>;

        /// Whether the column `name` of `row` is `NULL`.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn is_null(row: &Self::Row, name: &str) -> Result<bool, samavaya_db::Error>;

        /// Decodes the first column of `row`.
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn first<T>(row: &Self::Row) -> Result<T, samavaya_db::Error>
        where
            T: for<'r> samavaya_db::Decode<'r, Self> + samavaya_db::Type<Self>;

        /// Decodes the first column of `row` as an integer (counts and flags).
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn first_i64(row: &Self::Row) -> Result<i64, samavaya_db::Error>;

        /// Decodes the first column of `row` as a nullable float (averages).
        #[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
        fn first_f64(row: &Self::Row) -> Result<Option<f64>, samavaya_db::Error>;
    }
}

/// The query methods, the same for every backend once the types are concrete.
///
/// The driver's futures are boxed: inline, they make every builder future tens of kilobytes in
/// debug builds (`Any` holds each driver's), which overflows thread stacks once a few are nested.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
macro_rules! run_methods {
    () => {
        async fn fetch_all(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Vec<Self::Row>, samavaya_db::Error> {
            Box::pin(samavaya_db::Executor::fetch_all(
                conn,
                (samavaya_db::AssertSqlSafe(sql), Some(arguments)),
            ))
            .await
        }

        async fn fetch_optional(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Option<Self::Row>, samavaya_db::Error> {
            Box::pin(samavaya_db::Executor::fetch_optional(
                conn,
                (samavaya_db::AssertSqlSafe(sql), Some(arguments)),
            ))
            .await
        }

        async fn execute(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> Result<Self::QueryResult, samavaya_db::Error> {
            Box::pin(samavaya_db::Executor::execute(
                conn,
                (samavaya_db::AssertSqlSafe(sql), Some(arguments)),
            ))
            .await
        }

        fn fetch(
            conn: &mut Self::Connection,
            sql: String,
            arguments: Self::Arguments,
        ) -> impl Stream<Item = Result<Self::Row, samavaya_db::Error>> {
            samavaya_db::Executor::fetch(conn, (samavaya_db::AssertSqlSafe(sql), Some(arguments)))
        }

        fn get_i64(row: &Self::Row, name: &str) -> Result<i64, samavaya_db::Error> {
            samavaya_db::Row::try_get(row, name)
        }

        async fn execute_unprepared(conn: &mut Self::Connection, sql: String) -> Result<(), samavaya_db::Error> {
            Box::pin(samavaya_db::raw_sql(samavaya_db::AssertSqlSafe(sql)).execute(conn)).await?;
            Ok(())
        }

        fn int(value: i64) -> Value<Self> {
            Value::new(value)
        }

        fn text(value: String) -> Value<Self> {
            Value::untyped(samavaya_db::types::Untyped(value))
        }

        fn get<T>(row: &Self::Row, name: &str) -> Result<T, samavaya_db::Error>
        where
            T: for<'r> samavaya_db::Decode<'r, Self> + samavaya_db::Type<Self>,
        {
            samavaya_db::Row::try_get(row, name)
        }

        fn get_text(row: &Self::Row, name: &str) -> Result<String, samavaya_db::Error> {
            samavaya_db::Row::try_get(row, name)
        }

        fn is_null(row: &Self::Row, name: &str) -> Result<bool, samavaya_db::Error> {
            Ok(samavaya_db::ValueRef::is_null(&samavaya_db::Row::try_get_raw(
                row, name,
            )?))
        }

        fn first<T>(row: &Self::Row) -> Result<T, samavaya_db::Error>
        where
            T: for<'r> samavaya_db::Decode<'r, Self> + samavaya_db::Type<Self>,
        {
            samavaya_db::Row::try_get(row, 0)
        }

        fn first_i64(row: &Self::Row) -> Result<i64, samavaya_db::Error> {
            samavaya_db::Row::try_get(row, 0)
        }

        fn first_f64(row: &Self::Row) -> Result<Option<f64>, samavaya_db::Error> {
            samavaya_db::Row::try_get(row, 0)
        }
    };
}

/// Implements `Backend` for a concrete driver.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
macro_rules! impl_backend {
    (
        $db:ty, $as_db:ident, $into:ident,
        dialect($conn:ident) $dialect:expr,
        key_array($keys:ident) $key_array:expr
        $(, key_chunk $key_chunk:expr)?
    ) => {
        impl Backend for $db {}

        impl sealed::Sealed for $db {
            fn dialect($conn: &Self::Connection) -> Dialect {
                $dialect
            }

            fn arguments(_: &Self::Connection) -> Self::Arguments {
                Default::default()
            }

            fn bind_text(arguments: &mut Self::Arguments, text: String) -> Result<(), BoxDynError> {
                samavaya_db::Arguments::add(arguments, text)
            }

            fn arguments_for(_: Dialect) -> Self::Arguments {
                Default::default()
            }

            type Pool = samavaya_db::Pool<$db>;
            type PoolConnection = samavaya_db::PoolConnection<$db>;

            fn pool(pool: &AnyPool) -> Option<Self::Pool> {
                pool.$as_db().cloned()
            }

            async fn acquire(pool: &Self::Pool) -> Result<Self::PoolConnection, samavaya_db::Error> {
                Box::pin(pool.acquire()).await
            }

            fn connection(conn: &mut AnyConnection) -> Option<&mut Self::Connection> {
                conn.$as_db()
            }

            fn narrow(value: Value<Any>) -> Value<Self> {
                value.rebind(Narrowed(value.clone()))
            }

            #[allow(unused_variables, reason = "only Postgres binds the keys")]
            fn key_array<K: KeyArray>($keys: &[K]) -> Option<Value<Self>> {
                $key_array
            }

            $(
                fn key_chunk() -> usize {
                    $key_chunk
                }
            )?

            run_methods!();
        }

        impl crate::sql::Bind<$db> for Narrowed {
            fn bind(&self, arguments: &mut <$db as Database>::Arguments) -> Result<(), BoxDynError> {
                let mut any = samavaya_db::any::AnyArguments::from(std::mem::take(arguments));
                let result = self.0.bind(&mut any);
                *arguments = any.$into().expect("arguments made for one backend stay for it");
                result
            }
        }
    };
}

/// A value bound for `Any` in a query narrowed to a concrete backend.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
struct Narrowed(Value<Any>);

#[cfg(feature = "postgres")]
impl_backend!(
    samavaya_db::postgres::Postgres, as_postgres, into_postgres,
    dialect(_conn) Dialect::Postgres,
    key_array(keys) Some(Value::new(KeyList(keys.to_vec()))),
    key_chunk usize::MAX
);

#[cfg(feature = "_sqlite")]
impl_backend!(
    samavaya_db::sqlite::Sqlite, as_sqlite, into_sqlite,
    dialect(_conn) Dialect::Sqlite,
    key_array(keys) None
);

#[cfg(feature = "mysql")]
impl_backend!(
    samavaya_db::mysql::MySql, as_mysql, into_mysql,
    dialect(conn) if conn.is_mariadb() { Dialect::MariaDb } else { Dialect::MySql },
    key_array(keys) None
);

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl Backend for Any {}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl Returning for Any {}

#[cfg(feature = "postgres")]
impl Returning for samavaya_db::postgres::Postgres {}

#[cfg(feature = "_sqlite")]
impl Returning for samavaya_db::sqlite::Sqlite {}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl FullText for Any {}

#[cfg(feature = "postgres")]
impl FullText for samavaya_db::postgres::Postgres {}

#[cfg(feature = "mysql")]
impl FullText for samavaya_db::mysql::MySql {}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl sealed::Sealed for Any {
    fn dialect(conn: &AnyConnection) -> Dialect {
        use samavaya_db::any::AnyKind;

        match conn.kind() {
            #[cfg(feature = "postgres")]
            AnyKind::Postgres => Dialect::Postgres,
            #[cfg(feature = "mysql")]
            AnyKind::MySql if conn.is_mariadb() => Dialect::MariaDb,
            #[cfg(feature = "mysql")]
            AnyKind::MySql => Dialect::MySql,
            #[cfg(feature = "_sqlite")]
            AnyKind::Sqlite => Dialect::Sqlite,
            // `AnyKind` is non-exhaustive.
            #[allow(unreachable_patterns, reason = "every enabled backend is matched above")]
            _ => unreachable!("a connection is always to an enabled backend"),
        }
    }

    fn arguments(conn: &AnyConnection) -> samavaya_db::any::AnyArguments {
        samavaya_db::any::AnyArguments::for_kind(conn.kind())
    }

    fn bind_text(arguments: &mut samavaya_db::any::AnyArguments, text: String) -> Result<(), BoxDynError> {
        samavaya_db::Arguments::add(arguments, text)
    }

    fn arguments_for(dialect: Dialect) -> samavaya_db::any::AnyArguments {
        use samavaya_db::any::{AnyArguments, AnyKind};

        match dialect {
            #[cfg(feature = "postgres")]
            Dialect::Postgres => AnyArguments::for_kind(AnyKind::Postgres),
            #[cfg(feature = "mysql")]
            Dialect::MySql | Dialect::MariaDb => AnyArguments::for_kind(AnyKind::MySql),
            #[cfg(feature = "_sqlite")]
            Dialect::Sqlite => AnyArguments::for_kind(AnyKind::Sqlite),
            #[allow(unreachable_patterns, reason = "depends on the enabled backends")]
            _ => AnyArguments::default(),
        }
    }

    type Pool = AnyPool;
    type PoolConnection = samavaya_db::any::AnyPoolConnection;

    fn pool(pool: &AnyPool) -> Option<AnyPool> {
        Some(pool.clone())
    }

    async fn acquire(pool: &AnyPool) -> Result<Self::PoolConnection, samavaya_db::Error> {
        Box::pin(pool.acquire()).await
    }

    fn connection(conn: &mut AnyConnection) -> Option<&mut AnyConnection> {
        Some(conn)
    }

    fn narrow(value: Value<Any>) -> Value<Any> {
        value
    }

    #[allow(unused_variables, reason = "only Postgres binds the keys")]
    fn key_array<K: KeyArray>(keys: &[K]) -> Option<Value<Any>> {
        #[cfg(feature = "postgres")]
        return Some(Value::new(KeyList(keys.to_vec())));
        #[cfg(not(feature = "postgres"))]
        None
    }

    run_methods!();
}

/// A key type that binds as one Postgres array for batched loads: the integers, `String` and
/// `Uuid`. Other key types load with `IN` lists. Public only so the sealed backend trait can
/// name it; the module is private.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
pub trait KeyArray: Clone + 'static {
    #[cfg(feature = "postgres")]
    fn bind_postgres(keys: &[Self], arguments: &mut samavaya_db::postgres::PgArguments) -> Result<(), BoxDynError>;
}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
macro_rules! key_arrays {
    ($($(#[$cfg:meta])* $ty:ty),*) => {$(
        $(#[$cfg])*
        impl KeyArray for $ty {
            #[cfg(feature = "postgres")]
            fn bind_postgres(
                keys: &[Self],
                arguments: &mut samavaya_db::postgres::PgArguments,
            ) -> Result<(), BoxDynError> {
                samavaya_db::Arguments::add(arguments, keys.to_vec())
            }
        }
    )*};
}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
key_arrays!(
    i16,
    i32,
    i64,
    #[cfg(feature = "uuid")]
    samavaya_db::types::Uuid
);

/// Text keys bind as an untyped array literal, as text values bind untyped, so they compare with
/// `uuid`, enum and `citext` columns too.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl KeyArray for String {
    #[cfg(feature = "postgres")]
    fn bind_postgres(keys: &[Self], arguments: &mut samavaya_db::postgres::PgArguments) -> Result<(), BoxDynError> {
        let mut literal = String::from("{");
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                literal.push(',');
            }
            literal.push('"');
            for c in key.chars() {
                if c == '"' || c == '\\' {
                    literal.push('\\');
                }
                literal.push(c);
            }
            literal.push('"');
        }
        literal.push('}');
        samavaya_db::Arguments::add(arguments, samavaya_db::types::Untyped(literal))
    }
}

/// Keys bound as one array.
#[cfg(feature = "postgres")]
struct KeyList<K>(Vec<K>);

#[cfg(feature = "postgres")]
impl<K: KeyArray> crate::sql::Bind<samavaya_db::postgres::Postgres> for KeyList<K> {
    fn bind(&self, arguments: &mut samavaya_db::postgres::PgArguments) -> Result<(), BoxDynError> {
        K::bind_postgres(&self.0, arguments)
    }
}

/// The array through `Any`: the compiler binds it only for a Postgres connection.
#[cfg(feature = "postgres")]
impl<K: KeyArray> crate::sql::Bind<Any> for KeyList<K> {
    fn bind(&self, arguments: &mut samavaya_db::any::AnyArguments) -> Result<(), BoxDynError> {
        let mut postgres = std::mem::take(arguments)
            .into_postgres()
            .ok_or("a key array binds only for Postgres")?;
        let result = K::bind_postgres(&self.0, &mut postgres);
        *arguments = postgres.into();
        result
    }
}
