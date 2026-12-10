//! Runs in a transaction, with a `down`.

use samavaya::db::Transaction;
use samavaya::schema;

pub async fn up(_tx: &mut Transaction<'_>) -> samavaya::Result<()> {
    schema::create("mg_macro_authors", |t| {
        t.id();
        t.string("name");
    })
    .await
}

pub async fn down(_tx: &mut Transaction<'_>) -> samavaya::Result<()> {
    schema::drop("mg_macro_authors").await
}
