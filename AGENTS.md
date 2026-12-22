# AGENTS.md - Developer Guidelines for samavaya

## Project Overview

samavaya is the database toolkit and ORM for the karmaio ecosystem, and the official ORM of the kavi web framework.
It supports PostgreSQL, MySQL/MariaDB and SQLite. Its API is idiomatic, typed Rust.

samavaya is built for karmaio, a completion-based, thread-per-core, share-nothing runtime. Futures are `!Send` and I/O uses owned buffers (`BufResult`). Do not introduce runtime abstraction layers.

## Design Decisions

Locked design decisions live in `docs/decisions/`, one numbered record per decision, indexed in `docs/decisions/README.md`.

- Read the relevant records before changing anything they cover.
- Do not silently deviate from a locked decision. Raise the conflict instead.
- When a new decision is locked, add the next numbered record and update the index.

## Project Layout

```
samavaya/
├── Cargo.toml                 # workspace root
├── crates/
│   ├── samavaya-db/           # driver layer: one crate, one feature per backend
│   ├── samavaya/              # the ORM and query builder; re-exports samavaya-db as `samavaya::driver`
│   └── samavaya-macros/       # proc macros (query!, raw!, derives, #[model], create!, update!, migrations!); re-exported by samavaya
└── docs/decisions/            # locked design decisions
```

All crates are released together at the same version. `samavaya` depends on `samavaya-db` and `samavaya-macros` with exact `=x.y.z` requirements. `samavaya` doesn't build without a backend feature, so publish with one turned on for the verification build: `cargo publish --workspace --all-features`.

## Package Management, Build, Lint, and Test Commands

This is a multi-package cargo workspace. The standard cargo commands work.

- Format: `cargo fmt --all`
- Lint every backend combination, with the type integrations and the optional SQLite features grouped: `cargo hack --workspace --exclude samavaya --feature-powerset --exclude-features _backend,_net,_sqlite,sqlite-unbundled --group-features json,jiff,uuid,rust_decimal,bigdecimal,ipnet,ipnetwork,mac_address,bit-vec,serde --group-features sqlite-deserialize,sqlite-load-extension,sqlite-preupdate-hook,sqlite-regexp,sqlite-unlock-notify clippy --all-targets -- -D warnings`, then `samavaya` itself, which refuses to build without a backend: `cargo hack -p samavaya --feature-powerset --at-least-one-of postgres,mysql,sqlite --exclude-features _backend,_net,_sqlite,sqlite-unbundled --group-features json,jiff,uuid,rust_decimal,bigdecimal,ipnet,ipnetwork,mac_address,bit-vec,serde,factory,seeders --group-features sqlite-deserialize,sqlite-load-extension,sqlite-preupdate-hook,sqlite-regexp,sqlite-unlock-notify clippy --all-targets -- -D warnings`
- Lint each type integration with each backend: `cargo hack --each-feature --features postgres clippy --all-targets -- -D warnings`, and likewise with `mysql` and `sqlite`
- Test: `cargo test --workspace --all-features`

Like kavi, the workspace patches `karmaio` to a sibling checkout at `../karmaio/karmaio` (`[patch.crates-io]`), so samavaya can track unreleased karmaio changes. Cargo shows that checkout's own compiler warnings; only diagnostics under `crates/` are samavaya's.

### Database-backed tests

Integration tests read connection URLs from environment variables and skip a backend whose variable is unset:

- `SAMAVAYA_POSTGRES_URL`, for example `postgres://postgres:postgres@localhost:5432/samavaya`. The TLS tests run only when the server has TLS enabled; they verify it against `tests/fixtures/tls`, so give the server `localhost.der` and `localhost-key.der` (as PEM) for its certificate.
- `SAMAVAYA_POSTGRES_SOCKET`, the directory of the server's Unix socket, to test Unix socket connections
- `SAMAVAYA_MYSQL_URL`, for example `mysql://root:root@localhost:3306/samavaya`. The user needs to create users and grant them privileges (`WITH GRANT OPTION`), for the authentication tests. MySQL 8.4+ needs `--mysql-native-password=ON` to test `mysql_native_password`; that test is skipped otherwise.
- `SAMAVAYA_MYSQL_SOCKET`, the path of the server's Unix socket, to test Unix socket connections

The same variables test MariaDB, which the tests detect from the server version. To cover its authentication plugins, start it with `--plugin-load-add=auth_ed25519 --plugin-load-add=auth_parsec --plugin-load-add=auth_mysql_sha2`; plugins loaded at startup generate the RSA keys `caching_sha2_password` needs over plaintext. Also give it `--max-allowed-packet=64M`, MySQL's default, for the large-payload tests.

SQLite tests need no server: they use in-memory databases and files in the system's temporary directory. `sqlite-unbundled` links the system's SQLite and needs `libclang` for its build-time bindings.

`samavaya`'s SQL compiler has snapshot tests per dialect (`src/sql/tests.rs`, no server needed) and live tests that run its SQL against each configured server through `Any` (`src/sql/live_tests.rs`, using the same variables).

`samavaya`'s connection and transaction tests (`tests/db.rs`) run each scenario on SQLite and on each configured server; read replicas are tested with SQLite files standing in for the writer and its replicas. They share the process-wide connection registry, so each test registers connections under names of its own and selects them with `db::using_connection`, never through the registry's default; `tests/registry.rs`, a binary with a single test, covers the default. `tests/table.rs` runs `db::table` queries the same way, with each backend's DDL for its tables, `tests/macros.rs` covers `query!`, `raw!` and `#[derive(FromRow)]`, `tests/typed.rs` covers `#[derive(Table)]`, typed columns and typed expressions (date parts, arithmetic, aggregates and text functions, read alike on every backend) and comparisons with the current time, whose compile errors are `compile_fail` doctests on `Column` and `Typed`, `tests/models.rs` covers `#[model]`, `create!`, `update!`, fill structs (and fields they leave out), replicas and hooks (with `compile_fail` doctests in `src/model.rs`), `tests/soft_deletes.rs` covers local scopes and soft deletes (trashed rows in queries and relations, restoring, force deleting), `tests/columns.rs` covers field types that act as casts (enum columns, structs stored as JSON and JSON paths, embedded multi-column values, newtypes and newtype keys (with `compile_fail` doctests on `Newtype`), values stored as text, and with the `crypt` and `hash` features encrypted values, key rotation and password hashes), `tests/relations.rs` covers relation fields, eager loading, relation queries, conditions, aggregates, join-table writes and nested creates (from literals, from creates made elsewhere and from lists of them), `tests/through.rs` covers through relations (the intermediate join and its filters, eager loads, one-of-many picks across intermediate rows, conditions, aggregates, soft-deleted intermediate rows, a self-referencing tree and the read-only error, with `compile_fail` doctests on `HasManyThrough`), `tests/morphs.rs` covers polymorphic relations (`#[derive(Morph)]`, `MorphType` columns, `MorphTo` loads, conditions and writes, `MorphOne`/`MorphMany`, a through relation over one, `MorphToMany`/`MorphedByMany` over a join row with a `MorphKey`, and nested creates of each, with `compile_fail` doctests on `MorphTo`), `tests/join_rows.rs` covers typed join rows (`joined!` values, fill structs, required columns, join-row timestamps and `joined()` queries, with `compile_fail` doctests on `JoinValues` and `JoinFill`), `tests/pagination.rs` covers numbered, simple and cursor pagination, `tests/serialize.rs` covers serialization with the `serde` feature (columns, loaded relations and their aggregates under `rename_all`, join rows, morph relations and columns, `without_relations` and paginators; the macro's checks have unit tests in `samavaya-macros`), `tests/factories.rs` covers model factories (`factory` feature: definitions, states, `create!` overrides, sequences, `for_` and definition parents, `has` children and many-to-many join columns, recycling, `after_creating` and bulk `insert`; `Faker` has unit tests, and `#[factory]` a `compile_fail` doctest on `Factory`), `tests/seeders.rs`, one test because the event sink is process-wide, covers seeders (`seeders` feature: discovery, runs that call each seeder once, rollback on failure and muted events), `tests/backend_specific.rs` covers returning writes, Postgres-only query features, full-text search, MySQL's index hints and inserts that replace rows (with `compile_fail` doctests on `Returning`, `FullText`, `IndexHints`, `Replace` and `distinct_on`), `tests/schema.rs` covers the schema builder (`schema` feature): creating, altering and inspecting tables, generated columns, checks and the large-table options, SQLite's table rebuilds, and the types each column method decodes into, with SQL snapshots per dialect in `src/schema/tests.rs`, `tests/migrate.rs` covers the migration runner (`migrate` feature): batches, rollbacks, checksums, failures, the run lock, schema dumps and `migrations!` over the files in `tests/migrations/`. Schema dumps run the databases' own tools, so these tests need `pg_dump` and `psql`, `mysqldump` and `mysql` (or MariaDB's `mariadb-dump` and `mariadb`) and `sqlite3` on `PATH`, and the Postgres user needs to create databases, `tests/model_events.rs`, a binary with one test because the event sink is process-wide, covers model events, `tests/listen.rs`, likewise one test because query listeners are process-wide, covers `db::listen`, and `tests/reexport.rs` runs `cargo check` on the apps in `tests/reexport/`, which reach samavaya only through another crate's re-export or a renamed dependency, so every macro must use the path it is given rather than `::samavaya`; the macros' template parser has unit tests in `samavaya-macros`.

`tests/backends` runs one suite against every backend: each file in `tests/backends/suite/` is compiled once per backend, as a module whose parent defines `DB`. Put behaviour that must match across backends there, and backend-specific behaviour in that backend's own tests. Each test gets a schema (Postgres), database (MySQL) or file (SQLite) of its own, dropped afterwards, so tests may use plain table names. The MySQL user therefore needs to create and drop databases.

The same suite also runs through the run-time `Any` backend, in the `any-postgres`, `any-mysql` and `any-sqlite` test binaries (`tests/backends/any_*.rs`): one binary per target, because the suite's `Backend` trait can be implemented for `Any` only once per binary. Each backend's `Backend` impl lives in `tests/backends/targets/`, and the shared helpers in `tests/backends/harness.rs`.

## Porting From SQLx

The Postgres, MySQL and SQLite drivers and the core traits are ported from SQLx (MIT OR Apache-2.0), per decisions 0001–0004.

- Copy from the single pinned upstream commit recorded in `NOTICE` (created alongside the first ported file). Do not mix code from other commits.
- Start every ported file with a header naming its origin, for example `// Ported from SQLx: sqlx-postgres/src/message/bind.rs`.
- Keep `postgres/message`, `postgres/types`, `mysql/protocol`, `mysql/types` and their SQLite equivalents structurally close to upstream so upstream fixes stay diffable. Change import paths and trait bounds, not structure.
- Keep the SQLx copyright notice in `NOTICE` whenever ported code is present.

## Code Style Guidelines

### Naming Conventions

- **Traits**: `AsyncRead`, `Executor`, `Database` - PascalCase, descriptive
- **Structs/Enums**: `PgConnection`, `Op<T>` - PascalCase
- **Functions/Methods**: `from_raw`, `fetch_one`, `run` - snake_case
- **Variables**: `conn`, `raw`, `buf` - snake_case
- **Constants**: SCREAMING_SNAKE_CASE
- **Generic Type Parameters**: Single uppercase letter `T`, `S`, `F`, `B`

In case the above guidelines don't cover something, default to standard rust conventions.

### Visibility

- Use `pub(crate)` for module-level public items
- Use `pub` only for truly public API
- Use `pub(super)` for parent-visible items
- Keep implementation details private
- Backends inside `samavaya-db` share internals through `pub(crate)`, never through `#[doc(hidden)] pub`

### Async/Await

- Use `async fn` for async functions instead of `impl Future`, including in traits
- Do not add `Send` or `Sync` bounds to futures, connections, arguments or rows. Error boxes may be `Send + Sync`
- Do not use `BoxFuture` or `BoxStream`
- Use karmaio's `Stream` trait for streams, not `futures_core::Stream`
- Use `.await` directly without additional wrapping

### Error Handling

- Use `std::io::Result<T>` for std I/O operations
- Use `(std::io::Result<T>, B)` tuples for buffer-based I/O operations (`BufResult`)
- Propagate errors with `?` operator
- Document error conditions in doc comments

### Unsafe Code

- `unsafe` is denied workspace-wide
- The only exception is the SQLite FFI code in `samavaya-db`, behind a scoped `#[allow(unsafe_code)]`
- Every `unsafe` block needs a `// SAFETY:` comment stating the invariants it relies on

### Traits and trait implementations

- Add comments to public traits and functions explaining purpose and contract
- Use `#[inline]` on simple trait implementations

### Documentation

- Use complete sentences in documentation
- Document `unsafe` preconditions
- Mark feature-gated items with `#[cfg_attr(docsrs, doc(cfg(feature = "...")))]`

### Testing

- Use `#[test]` attribute for unit tests
- Group tests in the same module or in `tests/` directory
- Use descriptive test names: `test_name_describes_behavior`
- Cover cancellation: tests that drop futures mid-operation are first-class, since dropped I/O behaves differently on a completion runtime

### Module Organization

- Use `pub mod` for public modules
- Use `pub(crate) mod` for crate-internal modules
- Use `mod` for private modules
- Follow module hierarchy in file structure
  - Do not use the `mod.rs` file for the module entry point
  - Instead use a `<module>.rs` file in the parent module
