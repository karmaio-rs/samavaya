// Ported from SQLx: sqlx-postgres/src/types/ipnetwork/mod.rs

mod ipaddr;

// Parent module is named after the `ipnetwork` crate, this is named after the `IpNetwork` type.
#[allow(clippy::module_inception)]
mod ipnetwork;
