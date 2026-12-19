# Changelog

All notable changes to this project will be documented in this file.

The project follows [Semantic Versioning](https://semver.org/). During the 0.x alpha series, APIs and behavior may change between minor releases.

## [Unreleased]

## [0.1.0] - 2026-12-20

The first alpha release of `samavaya`, `samavaya-db` and `samavaya-macros`, released together at the same version.

### Added

- `samavaya-db`: PostgreSQL, MySQL/MariaDB and SQLite drivers for karmaio, ported from SQLx, with per-core pools for the network backends, a process-wide pool for SQLite, TLS through Rustls (verified against the given CA certificates or the operating system's trust store), MySQL zlib compression, and the run-time `Any` backend.
- Connections (`samavaya::db`): named connections with read replicas and sticky reads, ambient queries, scoped transactions with savepoints, after-commit work and transaction observers, retries after deadlocks and lost connections, and query listeners.
- Queries: the `db::table` query builder, raw SQL with `query!` and `raw!`, typed tables with `#[derive(Table)]`, typed columns and expressions, `#[derive(FromRow)]`, returning writes, Postgres-only features and full-text search.
- Models (`samavaya::model`): `#[model]`, `create!` and `update!` with nested creates, hooks and events, local scopes, soft deletes, `replicate`, and enum, JSON, embedded, newtype, encrypted (`crypt`) and password-hash (`hash`) columns.
- Relations: belongs-to, has-one and has-many, many-to-many with typed join rows, through and polymorphic relations, eager loading, relation conditions and aggregates.
- Pagination (`samavaya::pagination`): numbered, simple and cursor paginators.
- Schema builder (`schema`) and migration runner (`migrate`) with `migrations!`, checksums, run locks and schema dumps.
- `Serialize` for models, relations and paginators (`serde`), model factories with fake data (`factory`), and seeders (`seeders`).

[Unreleased]: https://github.com/karmaio-rs/samavaya/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/karmaio-rs/samavaya/releases/tag/v0.1.0
