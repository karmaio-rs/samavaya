use facade::samavaya;
pub async fn up(tx: &mut samavaya::db::Transaction<'_>) -> samavaya::Result<()> {
    samavaya::db::query!(tx, "CREATE TABLE notes (id INTEGER PRIMARY KEY)").execute().await?;
    Ok(())
}
