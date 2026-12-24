# Changelog

All notable changes to this project will be documented in this file.

The project follows [Semantic Versioning](https://semver.org/). Before 1.0, breaking changes are made only in minor releases (for example, 0.1 to 0.2).

## [Unreleased]

## [0.2.0] - 2026-12-24

Richer model writes, a fuller schema builder and some bugfixes. Requires Karmaio 0.3.

### Added

- `db::Scope` carries the default connection, transactions and sticky reads into spawned tasks.
- `create!` takes another create as a parent, and arrays or `Vec`s of creates as children.
- `#[derive(Fill)]` works for join rows, and `#[samavaya(sometimes)]` skips a column when its field holds no value.
- `insert_or_replace` on MySQL, MariaDB and SQLite, and `use_index`, `force_index` and `ignore_index` on MySQL and MariaDB.
- Schema tables: `temporary()`, `comment()`, `engine()`, `charset()` and `collation()`.
- Schema columns: `after()`, `first()`, `unsigned()`, `starting_value()`, `charset()`, `collation()` and `precision()`. `Pools::time_precision` sets the precision for a whole connection.
- Schema indexes: `full_text()` for `db::search`, and `using()` to choose an index method.
- `db::Text<T>` stores a value as text through `Display` and `FromStr`, such as an `IpAddr`.
- For code generic over models: `Model::SNAKE_NAME`, `Model::key_column()`, `RelationQuery::into_query`, and `with_trashed()` on every model's query.
- `Error::downcast_other` and `downcast_other_ref` return the application error passed to `Error::other`.
- `AnyConnectOptions::host` and `port` replace the URL's.

### Changed (breaking)

- `samavaya` needs a backend feature to compile: `postgres`, `mysql`, `sqlite` or `sqlite-unbundled`.
- `samavaya::prelude` no longer exports `Error`, `Result` and `Json`. Use `samavaya::Error`, `samavaya::Result` and `samavaya::db::Json`.
- `samavaya::Error` is no longer `Send` or `Sync`, so `Error::Other` can hold errors that aren't.
- Fields named beside a fill struct win over its fields, as in a struct literal: `create!(Post { user_id: user.id, ..input })` keeps `user.id`.
- `Blueprint::timestamps()` returns `Timestamps`, so a closure needs braces: `|t| { t.timestamps(); }`.
- `Pools::read` returns an error, rather than panicking, when the replica's backend isn't the writer's.
- A factory in a relation field of `update!` fails to compile. It used to panic.
- Hand-written trait implementations: `Model` requires `SNAKE_NAME` and `FromRow`, `RelationQuery` requires `into_query`, and `model::Timestamp` requires `now_with_precision`.

### Changed

- Several increments of one column in an `update!` add up, and otherwise the last write to a column wins.
- An `update!` on a query that sets no column runs no query and returns 0.
- `update_or_create` returns an error, rather than leaving out related creates, when it finds an existing model.
- Creating more than one model through a `has_one` is an error.
- The MySQL driver decodes unsigned columns into signed integers, and fails for values that don't fit.
- `db::after_commit` work keeps the sticky reads, `read_from_writer` and muted events of the scope that registered it.

## [0.1.0] - 2026-12-19

First alpha release of `samavaya`, `samavaya-db` and `samavaya-macros`.

### Added

- PostgreSQL, MySQL/MariaDB and SQLite drivers, ported from SQLx, plus the run-time `Any` backend.
- Named connections with read replicas, scoped transactions with savepoints, and retries after deadlocks and lost connections.
- The `db::table` query builder, raw SQL with `query!` and `raw!`, and typed tables, columns and expressions.
- Models with `#[model]`, `create!` and `update!`, hooks, events, scopes and soft deletes.
- Relations, including through and polymorphic relations, with eager loading, conditions and aggregates.
- Numbered, simple and cursor pagination.
- Optional features: `schema`, `migrate`, `serde`, `factory`, `seeders`, `crypt`, `hash`, `tls`, and integrations for common value types.

[Unreleased]: https://github.com/karmaio-rs/samavaya/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/karmaio-rs/samavaya/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/karmaio-rs/samavaya/releases/tag/v0.1.0
