# samavaya-db

PostgreSQL, MySQL and SQLite drivers for the [karmaio](https://github.com/karmaio-rs/karmaio) completion-based runtime.

> **Status:** alpha. The API may still change between 0.x releases.

The drivers are ported from [SQLx](https://github.com/launchbadge/sqlx).

`samavaya-db` is the driver layer of [samavaya](https://github.com/karmaio-rs/samavaya), the database toolkit and ORM for the karmaio ecosystem. It can be used on its own for raw SQL without the ORM.

## Design

- Futures are `!Send`, matching karmaio's thread-per-core, share-nothing model.
- Network I/O is completion-based with owned buffers.
- A `Pool` is a `Send + Sync` handle; behind it each worker thread has its own pool, with no locks on the acquire and release paths. `max_connections` is one budget shared by every thread. A caller checks a connection out and runs one query at a time on it.
- A connection left with unfinished work, such as a dropped transaction or query, is drained before it is reused.
- The `Any` backend picks the driver from the URL at run time, for code that should not name a backend. It is an enum over the enabled drivers, with no intermediate value type: a value is encoded and decoded by the driver the connection uses. `AnyPool` wraps that driver's own pool.
- SQLite runs each connection on its own worker thread, so queries never block a karmaio core. Its pool keeps idle connections in one list that every thread shares, since each connection costs a thread. Connections default to WAL journaling, a 5-second busy timeout, foreign keys and `BEGIN IMMEDIATE` transactions.

## Example

```rust,ignore
use samavaya_db::{postgres::PgPoolOptions, query_as};

// One pool handle, shared by every worker thread. Each thread gets its own connections.
let pool = PgPoolOptions::new()
    .max_connections(32)
    .connect_lazy("postgres://postgres:postgres@localhost/app")?;

let users: Vec<(i64, String)> = query_as("SELECT id, name FROM users WHERE active = $1")
    .bind(true)
    .fetch_all(&pool)
    .await?;
```

With the backend chosen at run time:

```rust,ignore
use samavaya_db::{any::AnyPool, query_as};

// Postgres, MySQL or SQLite, from the URL's scheme. SQL placeholders are passed through as
// written, so this query uses the target backend's syntax.
let pool = AnyPool::connect_lazy(&std::env::var("DATABASE_URL")?)?;

let users: Vec<(i64, String)> = query_as("SELECT id, name FROM users").fetch_all(&pool).await?;
```

## Feature flags

No features are enabled by default.

| Feature    | Enables                   |
|------------|---------------------------|
| `postgres` | PostgreSQL driver         |
| `mysql`    | MySQL and MariaDB driver  |
| `mysql-ed25519` | MariaDB's Ed25519 logins, `client_ed25519` and `parsec`. Without it, connecting as a user with either plugin fails with a configuration error. |
| `mysql-rsa` | RSA password encryption for MySQL's `caching_sha2_password` and `sha256_password` over plaintext connections. Not needed over TLS or Unix sockets. |
| `mysql-compression` | zlib protocol compression for MySQL and MariaDB, in pure Rust. Off on each connection until enabled with `MySqlConnectOptions::compression` or `?compression=zlib`; worth it on slow links, not usually within a data centre. zstd is not supported. |
| `sqlite`   | SQLite driver, with SQLite built from bundled source and linked statically. Needs a C compiler. |
| `sqlite-unbundled` | SQLite driver, linked against the system's SQLite instead. Generates bindings at build time, which needs `libclang`. |
| `sqlite-deserialize`, `sqlite-load-extension`, `sqlite-preupdate-hook`, `sqlite-regexp`, `sqlite-unlock-notify` | Optional SQLite features: serializing databases to memory, loading extensions, the preupdate hook, a `REGEXP` function, and waiting on shared-cache locks. The bundled SQLite supports all of them; a system SQLite may be built without some, as macOS's is without extension loading, the preupdate hook and unlock notification. |
| `tls`      | TLS for the network drivers, with Rustls. No crypto provider is selected: install a process-wide default provider, or pass your own client configuration. Verifying the server's certificate needs root certificates: a CA file (`sslrootcert`, `ssl-ca`), or `system` for the operating system's trust store. |

Type integrations, each mapping a crate's types to SQL types: `json` (`serde_json`), `jiff`, `uuid`, `rust_decimal`, `bigdecimal`, `ipnet`, `ipnetwork`, `mac_address` and `bit-vec`. Postgres supports all of them; MySQL supports `json`, `jiff`, `uuid`, `rust_decimal` and `bigdecimal`; SQLite supports `json`, `jiff` and `uuid`.

The `Any` backend exists whenever a driver is enabled. It supports the types all three drivers support, whichever are enabled, so enabling another driver never removes one: `bool`, `i8` to `i64`, `f32`, `f64`, strings, bytes, `Text<T>`, and with their features `Json<T>`, jiff's `civil::Date`, `civil::Time`, `civil::DateTime` and `Timestamp`, and `Uuid`. Use a driver's own types, such as decimals or Postgres arrays, with that driver directly.

`serde` turns on serde support in the type integrations that are enabled.

## Logging

Executed statements are logged through [`tracing`](https://docs.rs/tracing) under the `samavaya::query` target: every statement at `DEBUG`, and statements slower than one second at `WARN`. Change this with `ConnectOptions::log_statements` and `log_slow_statements`.

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
