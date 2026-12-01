# samavaya

The database toolkit and ORM for the [karmaio](https://github.com/karmaio-rs/karmaio) ecosystem, and the official ORM of the [kavi](https://github.com/karmaio-rs/kavi) web framework.

> **Status:** pre-alpha. The driver layer is being built; the ORM has not started.

samavaya aims for an expressive ORM and query builder in idiomatic, typed Rust. It supports PostgreSQL, MySQL/MariaDB and SQLite.

## Crates

| Crate | Purpose | Status |
|---|---|---|
| [`samavaya-db`](crates/samavaya-db) | Driver layer: connections, pools, transactions, types and raw SQL. Usable on its own. | In progress |
| `samavaya` | The ORM, built on `samavaya-db`. | Not started |
| `samavaya-macros` | Procedural macros for the ORM. | Not started |

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
