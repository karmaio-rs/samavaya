# samavaya

The ORM and query builder for the [karmaio](https://github.com/karmaio-rs/karmaio) runtime, and the official ORM of the kavi web framework.

> **Status:** pre-alpha, under construction. The driver layer, [`samavaya-db`](../samavaya-db), works, and this crate re-exports it as `samavaya::driver`. So far this crate adds named connections, scoped transactions, a query builder (`db::table`), raw SQL with captured values (`db::query!`), `#[derive(FromRow)]`, typed columns for tables without a model (`#[derive(Table)]`), models (`#[model]`, `create!`, `update!`, hooks and events), local scopes and soft deletes, enum, JSON and embedded columns, encrypted columns and password hashes (behind the `crypt` and `hash` features), relations and eager loading, pagination, the schema builder (`samavaya::schema`, behind the `schema` feature), and migrations with schema dumps (`samavaya::migrate`, behind the `migrate` feature).

Its API is expressive, typed Rust: typed columns, values and projections over one SQL compiler for PostgreSQL, MySQL/MariaDB and SQLite.

## License

Licensed under either the Apache License, Version 2.0 or the MIT License, at your option.
