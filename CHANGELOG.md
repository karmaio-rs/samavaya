# Changelog

All notable changes to this project will be documented in this file.

The project follows [Semantic Versioning](https://semver.org/). Before 1.0, breaking changes are made only in minor releases (for example, 0.1 to 0.2).

## [Unreleased]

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

[Unreleased]: https://github.com/karmaio-rs/samavaya/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/karmaio-rs/samavaya/releases/tag/v0.1.0
