//! Runs without a transaction, and has no `down`.

use samavaya::db::Connection;

pub async fn up(conn: &Connection) -> samavaya::Result<()> {
    conn.schema()
        .table("mg_macro_authors", |t| {
            t.index("name");
        })
        .await
}
