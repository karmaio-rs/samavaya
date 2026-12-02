# samavaya-db

PostgreSQL, MySQL and SQLite drivers for the [karmaio](https://github.com/karmaio-rs/karmaio) completion-based runtime.

> **Status:** pre-alpha. The driver layer is being ported from [SQLx](https://github.com/launchbadge/sqlx) and is not usable yet.

`samavaya-db` is the driver layer of [samavaya](https://github.com/karmaio-rs/samavaya), the database toolkit and ORM for the karmaio ecosystem. It can be used on its own for raw SQL without the ORM.

## Design

- Futures are `!Send`, matching karmaio's thread-per-core, share-nothing model.
- Network I/O is completion-based with owned buffers.
- A caller checks a connection out of a per-core pool and runs one query at a time on it. SQLite runs each connection on its own worker thread behind a process-wide pool.

## Feature flags

No features are enabled by default.

| Feature    | Enables                   |
|------------|---------------------------|
| `postgres` | PostgreSQL driver         |
| `mysql`    | MySQL and MariaDB driver  |
| `sqlite`   | SQLite driver             |
| `tls`      | TLS for the PostgreSQL and MySQL drivers, using a Rustls client configuration you provide |

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
