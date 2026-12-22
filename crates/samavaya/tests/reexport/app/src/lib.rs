// The app depends on `facade` only, so `::samavaya` doesn't resolve here.
use facade::samavaya::db::{self, Builder};
use facade::samavaya::model::{self, BelongsTo, CreateBuilder, Faker, HasMany, create, factory, model, update};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, db::Newtype)]
#[samavaya(crate = "facade::samavaya")]
pub struct UserId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, model::Enum)]
#[samavaya(crate = "facade::samavaya")]
pub enum Plan { Free, Pro }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Json)]
#[samavaya(crate = "facade::samavaya")]
pub struct Prefs { pub theme: String }

#[derive(Clone, Debug, PartialEq, Serialize, db::Embed)]
#[samavaya(crate = "facade::samavaya")]
pub struct Money { pub amount: i64, pub currency: String }

#[model(crate = "facade::samavaya")]
pub struct User {
    pub id: UserId,
    pub name: String,
    pub plan: Plan,
    pub prefs: Prefs,
    #[samavaya(embed)]
    pub balance: Money,
    pub posts: HasMany<Post>,
}

// With samavaya's `serde` feature, `#[model]` derives `Serialize` and reads `#[serde(..)]`.
#[model(crate = "facade::samavaya")]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub id: i64,
    pub user_id: UserId,
    pub title: String,
    pub user: BelongsTo<User>,
}

#[factory(User, crate = "facade::samavaya")]
pub struct UserFactory;

impl UserFactory {
    fn definition(fake: &mut Faker) -> CreateBuilder<User> {
        create!(User {
            name: fake.name(),
            plan: Plan::Free,
            prefs: (Prefs { theme: "dark".into() }),
            balance: (Money { amount: 0, currency: "EUR".into() }),
        })
    }
}

#[db::seeder(default, crate = "facade::samavaya")]
async fn users() -> facade::samavaya::Result<()> {
    User::factory().count(2).create().await?;
    Ok(())
}

fn serializes(post: &Post) -> impl Serialize + '_ {
    post
}

#[derive(model::Morph)]
#[samavaya(crate = "facade::samavaya")]
pub enum Owner { User(User) }

#[derive(Clone, Debug, PartialEq, db::Table)]
#[samavaya(crate = "facade::samavaya")]
pub struct Tagging { pub tag_id: i64 }

#[derive(model::Fill)]
#[samavaya(fills = Post, crate = "facade::samavaya")]
pub struct PostInput { pub title: String }

#[derive(model::Fill)]
#[samavaya(joins = Tagging, crate = "facade::samavaya")]
pub struct TagInput { pub tag_id: i64 }

pub async fn uses(user: &User, mut post: Post, input: PostInput) -> facade::samavaya::Result<()> {
    let id = 5_i64;
    let _q = db::query!("SELECT * FROM users WHERE id = {id}");
    let _e: db::Expr = db::raw!("votes > {id}");
    let ids = [1_i64, 2];
    let _l = db::query!("SELECT * FROM users WHERE id IN ({...ids})");
    let _p = create!(Post { title: "x", user }).await?;
    let _r = create!(user.posts() { title: "y" }).await?;
    update!(post { title: "z" }).await?;
    update!(Post::query().filter(Post::id.eq(1)) { title: "w" }).await?;
    let _f = create!(Post { user, ..input }).await?;
    let _m = facade::samavaya::migrate::migrations!("migrations");
    let _v: db::Values = db::values! { name: "a" };
    let _b: Builder<User> = User::query().filter(User::id.eq(UserId(1)));
    let _j: model::JoinValues<Tagging> = model::joined!(Tagging { ..TagInput { tag_id: 1 } });
    let _s = serializes(&post);
    let _u = User::factory().create().await?;
    let mut seeders = db::Seeders::new();
    seeders.discover(env!("CARGO_CRATE_NAME"));
    Ok(())
}
