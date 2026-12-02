# samavaya-db

PostgreSQL, MySQL and SQLite drivers for the [karmaio](https://github.com/karmaio-rs/karmaio) completion-based runtime.

> **Status:** pre-alpha. The drivers are being ported from [SQLx](https://github.com/launchbadge/sqlx). The PostgreSQL driver works; connection pools, MySQL and SQLite are next.

`samavaya-db` is the driver layer of [samavaya](https://github.com/karmaio-rs/samavaya), the database toolkit and ORM for the karmaio ecosystem. It can be used on its own for raw SQL without the ORM.

## Design

- Futures are `!Send`, matching karmaio's thread-per-core, share-nothing model.
- Network I/O is completion-based with owned buffers.
- A caller checks a connection out of a per-core pool and runs one query at a time on it. SQLite runs each connection on its own worker thread behind a process-wide pool.

## Example

```rust,ignore
use samavaya_db::{Connection, postgres::PgConnection, query_as};

let mut conn = PgConnection::connect("postgres://postgres:postgres@localhost/app").await?;

let users: Vec<(i64, String)> = query_as("SELECT id, name FROM users WHERE active = $1")
    .bind(true)
    .fetch_all(&mut conn)
    .await?;
```

## Feature flags

No features are enabled by default.

| Feature    | Enables                   |
|------------|---------------------------|
| `postgres` | PostgreSQL driver         |
| `mysql`    | MySQL and MariaDB driver (not yet ported) |
| `sqlite`   | SQLite driver (not yet ported) |
| `tls`      | TLS for the network drivers, with Rustls. No crypto provider is selected: install a process-wide default provider, or pass your own client configuration. |

Type integrations, each mapping a crate's types to SQL types: `json` (`serde_json`), `chrono`, `time`, `uuid`, `rust_decimal`, `bigdecimal`, `ipnet`, `ipnetwork`, `mac_address` and `bit-vec`.

## Logging

Executed statements are logged through [`tracing`](https://docs.rs/tracing) under the `samavaya::query` target: every statement at `DEBUG`, and statements slower than one second at `WARN`. Change this with `ConnectOptions::log_statements` and `log_slow_statements`.

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
