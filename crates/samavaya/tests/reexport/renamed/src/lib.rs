use orm::db;
use orm::model::{create, model};

#[model(crate = "::orm")]
pub struct Note { pub id: i64, pub body: String }

pub async fn uses() -> orm::Result<()> {
    let id = 1_i64;
    let _q = db::query!("SELECT * FROM notes WHERE id = {id}");
    let _n = create!(Note { body: "hi" }).await?;
    Ok(())
}
