//! Code written once against the core traits, as the ORM will be, instantiated for this backend.

use samavaya_db::{
    Acquire, ColumnIndex, Connection, Decode, Encode, Error, Executor, Row, Type, query, query_scalar, raw_sql,
};

use super::DB;
use crate::{Backend, TestDb, with_db};

async fn insert<'e, D, E>(executor: E, name: &str) -> Result<(), Error>
where
    D: Backend,
    E: Executor<'e, Database = D>,
    String: Type<D> + Encode<D>,
{
    query(D::sql("INSERT INTO names (name) VALUES (?)"))
        .bind(name.to_owned())
        .execute(executor)
        .await?;
    Ok(())
}

async fn insert_via<'a, D, A>(acquire: A, name: &str) -> Result<(), Error>
where
    D: Backend,
    A: Acquire<'a, Database = D>,
    for<'c> &'c mut D::Connection: Executor<'c, Database = D>,
    String: Type<D> + Encode<D>,
{
    let mut conn = acquire.acquire().await?;
    insert(&mut *conn, name).await
}

async fn names<'e, D, E>(executor: E) -> Result<Vec<String>, Error>
where
    D: Backend,
    E: Executor<'e, Database = D>,
    String: Type<D> + for<'r> Decode<'r, D>,
    for<'r> &'r str: ColumnIndex<D::Row>,
{
    let rows = query("SELECT name FROM names ORDER BY name")
        .fetch_all(executor)
        .await?;
    rows.iter().map(|row| row.try_get("name")).collect()
}

async fn exercise<D>(db: &TestDb<D>) -> Result<(), Error>
where
    D: Backend,
    for<'c> &'c mut D::Connection: Executor<'c, Database = D>,
    for<'p> &'p D::Pool: Executor<'p, Database = D> + Acquire<'p, Database = D>,
    String: Type<D> + Encode<D> + for<'r> Decode<'r, D>,
    i64: Type<D> + for<'r> Decode<'r, D>,
    usize: ColumnIndex<D::Row>,
    for<'r> &'r str: ColumnIndex<D::Row>,
{
    let pool = db.pool(2);
    raw_sql("CREATE TABLE names (name VARCHAR(20) NOT NULL)")
        .execute(&pool)
        .await?;

    insert(&pool, "a").await?;

    let mut pooled = Acquire::acquire(&pool).await?;
    insert(&mut *pooled, "b").await?;
    drop(pooled);

    let mut tx = Acquire::begin(&pool).await?;
    insert(&mut *tx, "c").await?;
    tx.commit().await?;

    insert_via(&pool, "d").await?;

    let mut conn = db.connect().await;
    insert(&mut conn, "e").await?;
    insert_via(&mut conn, "f").await?;
    // `Acquire` is in scope too, so `conn.begin()` would be ambiguous.
    let mut tx = Connection::begin(&mut conn).await?;
    insert_via(&mut tx, "g").await?;
    tx.commit().await?;

    let total: i64 = query_scalar("SELECT COUNT(*) FROM names").fetch_one(&mut conn).await?;
    assert_eq!(total, 7);
    conn.close().await?;

    assert_eq!(names(&pool).await?, ["a", "b", "c", "d", "e", "f", "g"]);
    Ok(())
}

#[test]
fn the_core_traits_work_in_generic_code() {
    with_db::<DB>(async |db| exercise(db).await.expect("generic code"));
}
