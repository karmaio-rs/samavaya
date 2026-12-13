// Ported from SQLx: sqlx-sqlite/src/types/mod.rs

//! Conversions between Rust and **SQLite** types.
//!
//! # Types
//!
//! | Rust type                             | SQLite type(s)                                       |
//! |---------------------------------------|------------------------------------------------------|
//! | `bool`                                | BOOLEAN                                              |
//! | `i8`                                  | INTEGER                                              |
//! | `i16`                                 | INTEGER                                              |
//! | `i32`                                 | INTEGER, INT4                                        |
//! | `i64`                                 | BIGINT, INT8                                         |
//! | `u8`                                  | INTEGER                                              |
//! | `u16`                                 | INTEGER                                              |
//! | `u32`                                 | INTEGER                                              |
//! | `u64`                                 | INTEGER (Decode only; see note)                      |
//! | `f32`                                 | REAL                                                 |
//! | `f64`                                 | REAL                                                 |
//! | `&str`, [`String`]                    | TEXT                                                 |
//! | `&[u8]`, `Vec<u8>`                    | BLOB                                                 |
//!
//! #### Note: Unsigned Integers
//! Decoding of unsigned integer types simply performs a checked conversion
//! to ensure that overflow does not occur.
//!
//! Encoding of the unsigned integer types `u8`, `u16` and `u32` is implemented by zero-extending to
//! the next-larger signed type. So `u8` becomes `i16`, `u16` becomes `i32`, and `u32` becomes `i64`
//! while still retaining their semantic values.
//!
//! SQLite stores integers in a variable-width encoding and always handles them in memory as 64-bit
//! signed values, so no space is wasted by this implicit widening.
//!
//! However, there is no corresponding larger type for `u64` in SQLite
//! (it would require a native 16-byte integer, i.e. the equivalent of `i128`),
//! and so encoding is not supported for this type.
//!
//! Bit-casting `u64` to `i64`, or storing it as `REAL`, `BLOB` or `TEXT`,
//! would change the semantics of the value in SQL and so violates the principle of least surprise.
//!
//! ### [`jiff`](https://crates.io/crates/jiff)
//!
//! Requires the `jiff` Cargo feature flag.
//!
//! | Rust type                             | Sqlite type(s)                                       |
//! |---------------------------------------|------------------------------------------------------|
//! | `jiff::Timestamp`                     | DATETIME (TEXT, INTEGER)                             |
//! | `jiff::civil::DateTime`               | DATETIME (TEXT, INTEGER)                             |
//! | `jiff::civil::Date`                   | DATE (TEXT only)                                     |
//! | `jiff::civil::Time`                   | TIME (TEXT only)                                     |
//!
//! ##### NOTE: `DATETIME` conversions
//! SQLite may represent `DATETIME` values as `TEXT`, `REAL` or `INTEGER`; which one is up to
//! how you store them. Decoding infers the format from the value's type:
//!
//! * If `TEXT`, an ISO 8601 date and time, with or without an offset (`Z`, `+HH:MM`), a `T` or
//!   a space between the date and the time, and optional seconds and fraction. A value without
//!   an offset decodes as a `Timestamp` in UTC; one with an offset decodes as a
//!   `civil::DateTime` in UTC.
//! * If `INTEGER`, the seconds since January 1, 1970 00:00 UTC, as `unixepoch()` returns them.
//! * `REAL` Julian days are not supported.
//!
//! `Timestamp` encodes as RFC 3339 in UTC (`2024-02-29T13:45:01.25+00:00`), and
//! `civil::DateTime` as SQLite's own format (`2024-02-29 13:45:01.25`), which `datetime()` and
//! `DEFAULT CURRENT_TIMESTAMP` use too.
//!
//! ##### NOTE: comparing `DATETIME` values
//! SQLite compares these strings as text, so values in the two formats don't compare
//! consistently with each other, and a fraction sorts before a whole second. Pick one type
//! per column: `civil::DateTime` to match SQLite's functions, or `Timestamp` for explicit UTC.
//!
//! [`decimal.c`]: https://www.sqlite.org/floatingpoint.html#the_decimal_c_extension
//! [amalgamation]: https://www.sqlite.org/amalgamation.html
//! [type-affinity]: https://www.sqlite.org/datatype3.html#type_affinity
//! [the `Text` adapter]: crate::types::Text

mod bool;
mod bytes;
mod float;
mod int;
#[cfg(feature = "jiff")]
mod jiff;
#[cfg(feature = "json")]
mod json;
mod str;
mod text;
mod uint;
#[cfg(feature = "uuid")]
mod uuid;
