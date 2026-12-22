# samavaya

The ORM and query builder for the [karmaio](https://github.com/karmaio-rs/karmaio) runtime, and the official ORM of the kavi web framework. It supports PostgreSQL, MySQL/MariaDB and SQLite.

> **Status:** alpha. The API may still change between 0.x releases.

Its API is expressive, typed Rust: typed columns, values and projections over one SQL compiler for every backend.

## Example

```rust,ignore
use samavaya::driver::any::AnyPool;
use samavaya::driver::types::jiff::Timestamp;
use samavaya::prelude::*;

#[model]
pub struct Post {
    pub id: i64,
    pub title: String,
    #[samavaya(db_default)]
    pub votes: i32,
    pub user_id: i64,
    pub user: BelongsTo<User>,
    pub comments: HasMany<Comment>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

// Connections are named; the first one registered is the default.
db::register("main", AnyPool::connect_lazy("postgres://localhost/app")?);

let mut post = create!(Post { title: "Hello", user: &user }).await?;
update!(post { votes += 1 }).await?;

let popular = Post::query()
    .filter(Post::votes.gt(100))
    .with((Post::user, Post::comments))
    .order_by(Post::created_at.desc())
    .paginate(15)
    .page(2)
    .await?;

let totals: Vec<(i64, i64, Option<i64>)> = Post::query()
    .select((Post::user_id, Post::id.count(), Post::votes.sum()))
    .group_by([Post::user_id])
    .get()
    .await?;

db::transaction(async |tx| {
    db::table("audit").insert(values! { action: "publish", post_id: post.id }).await?;
    post.delete().await
})
.await?;
```

## What's in it

- **Connections** (`samavaya::db`): named connection pools with read replicas, ambient queries, scoped transactions with savepoints, after-commit work and transaction observers, retries after deadlocks and lost connections, and query listeners.
- **Queries**: a query builder (`db::table`), raw SQL with captured values (`db::query!`), typed tables (`#[derive(Table)]`) and typed expressions, `#[derive(FromRow)]`, returning writes, Postgres features, full-text search, MySQL index hints and inserts that replace rows.
- **Models** (`samavaya::model`): `#[model]`, `create!` and `update!`, creates that make related models in one transaction, structs that fill writes from request input (`#[derive(Fill)]`), hooks and events, local scopes, soft deletes, enum, JSON, text, embedded, newtype, encrypted and password-hash columns.
- **Relations**: belongs-to, has-one/many, many-to-many with typed join rows, through and polymorphic relations; eager loading, relation conditions and aggregates.
- **Pagination** (`samavaya::pagination`): numbered, simple and cursor pages.
- **Serialization**: with the `serde` feature, models, their loaded relations and aggregates, and paginators implement `Serialize`.
- **Factories and seeders**: model factories with fake data (`#[factory]`), and seeders (`#[seeder]`) run in one transaction.
- **Schema and migrations** (`samavaya::schema`, `samavaya::migrate`): the schema builder and a migration runner with checksums, locks and schema dumps.

`samavaya::prelude` imports what most code uses. The driver layer, [`samavaya-db`](https://docs.rs/samavaya-db), is re-exported as `samavaya::driver`.

## Re-exporting samavaya

A crate that builds on samavaya can re-export it, so its users don't depend on samavaya themselves. The function-like macros (`query!`, `raw!`, `create!`, `update!`, `migrations!`, `values!`, `joined!`) find samavaya through any re-export or renamed dependency on their own. The derives and `#[model]` name `::samavaya` unless told otherwise: give them the path with `#[samavaya(crate = "my_framework::samavaya")]` (or `#[model(crate = "..")]`).

## Feature flags

No features are enabled by default. Enable at least one backend.

| Feature | Enables |
|---|---|
| `postgres`, `mysql`, `sqlite` (or `sqlite-unbundled`) | The backends, and the driver options `samavaya-db` documents (`tls`, `mysql-rsa`, `mysql-ed25519`, `mysql-compression`, the optional SQLite features). |
| `json`, `jiff`, `uuid`, `rust_decimal`, `bigdecimal`, `ipnet`, `ipnetwork`, `mac_address`, `bit-vec` | Type integrations, forwarded to `samavaya-db`. |
| `schema` | The schema builder, `samavaya::schema`. |
| `migrate` | The migration runner and `migrations!`, `samavaya::migrate`; turns on `schema`. |
| `crypt` | Encrypted columns, `samavaya::crypt`. |
| `hash` | Password hashes, `samavaya::hash`. |
| `serde` | `Serialize` for models, relations and paginators, and serde support in the type integrations. |
| `factory` | Model factories and fake data: `#[factory]`, `Factory` and `Faker` in `samavaya::model`. |
| `seeders` | Seeders: `#[seeder]` and `Seeders` in `samavaya::db`. |

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
