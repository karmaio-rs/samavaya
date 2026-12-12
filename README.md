# samavaya

The database toolkit and ORM for the [karmaio](https://github.com/karmaio-rs/karmaio) ecosystem, and the official ORM of the [kavi](https://github.com/karmaio-rs/kavi) web framework.

> **Status:** pre-alpha. The drivers, the query builder, models with relations, the schema builder and migrations work; the API may still change before a first release.

samavaya aims for an expressive ORM and query builder in idiomatic, typed Rust. It supports PostgreSQL, MySQL/MariaDB and SQLite.

## Crates

| Crate | Purpose |
|---|---|
| [`samavaya`](crates/samavaya) | The ORM and query builder: named connections and scoped transactions, `db::table`, raw SQL with `query!`, typed tables and expressions, models with relations, pagination, the schema builder and migrations. |
| [`samavaya-db`](crates/samavaya-db) | The driver layer: connections, pools, transactions, types and raw SQL. Usable on its own. |
| [`samavaya-macros`](crates/samavaya-macros) | The procedural macros, re-exported by `samavaya`. |

All three are released together at the same version.

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
