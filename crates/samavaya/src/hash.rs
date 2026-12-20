//! Password hashes: [`PasswordHash`], made and checked with Argon2id on karmaio's blocking pool,
//! so hashing never stalls a core.
//!
//! ```rust,ignore
//! use samavaya::hash::{self, PasswordHash};
//!
//! #[model]
//! pub struct User {
//!     pub id: i64,
//!     pub email: String,
//!     pub password: PasswordHash,
//! }
//!
//! let user = create!(User { email, password: hash::make(&form.password).await? }).await?;
//! if hash::check(&attempt, &user.password).await { /* signed in */ }
//! ```
//!
//! Hashes are PHC strings, `$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`, about 100
//! characters: back the column with `text` or `varchar(255)`.

use std::fmt;
use std::sync::RwLock;

use argon2::password_hash::phc::PasswordHash as Phc;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use samavaya_db::encode::IsNull;
use samavaya_db::error::BoxDynError;
use samavaya_db::types::Type;
use samavaya_db::{Database, Decode, Encode};

use crate::error::{Error, Result};

/// Argon2id's cost: how much memory and time each hash takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    /// Memory per hash, in KiB.
    pub memory_kib: u32,
    /// Passes over that memory.
    pub iterations: u32,
    /// Lanes computed side by side.
    pub parallelism: u32,
}

impl Cost {
    /// OWASP's minimum for Argon2id: 19 MiB, 2 iterations, 1 lane.
    pub const DEFAULT: Self = Self {
        memory_kib: Params::DEFAULT_M_COST,
        iterations: Params::DEFAULT_T_COST,
        parallelism: Params::DEFAULT_P_COST,
    };

    fn params(self) -> std::result::Result<Params, argon2::Error> {
        Params::new(self.memory_kib, self.iterations, self.parallelism, None)
    }
}

impl Default for Cost {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The cost of new hashes.
static COST: RwLock<Cost> = RwLock::new(Cost::DEFAULT);

fn cost() -> Cost {
    *COST.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Sets the cost of new hashes; the default is [`Cost::DEFAULT`]. Tests can lower it.
///
/// # Panics
///
/// Panics if Argon2 rejects the cost: less than 8 KiB of memory per lane, no iterations, or no
/// lanes.
pub fn set_cost(cost: Cost) {
    if let Err(error) = cost.params() {
        panic!("invalid Argon2 cost {cost:?}: {error}");
    }
    *COST.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = cost;
}

/// An Argon2id password hash, as a model field stores it. Its `Debug` hides it, and it has no
/// `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// The hash, as stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash([redacted])")
    }
}

/// Hashes `password` with a random salt.
///
/// # Errors
///
/// Returns an error if hashing fails, for example when the system has no randomness for the salt.
pub async fn make(password: &str) -> Result<PasswordHash> {
    let password = password.to_owned();
    let params = cost().params().expect("set_cost checks the cost");
    // The blocking pool hands back argon2's own error, which is `Send`, and it's converted here.
    karmaio::runtime::spawn_blocking(move || hash_blocking(&password, params))
        .await
        .map_err(|_| Error::other("password hashing stopped"))?
        .map_err(hash_error)
}

/// Hashes `password` on the current thread, for factories, which hash each password once.
#[cfg(all(feature = "factory", feature = "_backend"))]
pub(crate) fn make_blocking(password: &str) -> Result<PasswordHash> {
    hash_blocking(password, cost().params().expect("set_cost checks the cost")).map_err(hash_error)
}

fn hash_blocking(
    password: &str,
    params: argon2::Params,
) -> std::result::Result<PasswordHash, argon2::password_hash::Error> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .map(|hash| PasswordHash(hash.to_string()))
}

fn hash_error(error: argon2::password_hash::Error) -> Error {
    Error::other(format!("couldn't hash the password: {error}"))
}

/// Whether `password` matches `hash`. A hash that isn't a valid Argon2 PHC string matches nothing.
pub async fn check(password: &str, hash: &PasswordHash) -> bool {
    let (password, hash) = (password.to_owned(), hash.0.clone());
    karmaio::runtime::spawn_blocking(move || {
        Phc::new(&hash).is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
    })
    .await
    .unwrap_or(false)
}

/// Whether `hash` was made with another algorithm or cost than [`set_cost`]'s, so it should be
/// made again the next time its password is checked.
pub fn needs_rehash(hash: &PasswordHash) -> bool {
    let Ok(parsed) = Phc::new(&hash.0) else {
        return true;
    };
    let current = cost();
    let same_cost = Params::try_from(&parsed).is_ok_and(|params| {
        (params.m_cost(), params.t_cost(), params.p_cost())
            == (current.memory_kib, current.iterations, current.parallelism)
    });
    !(same_cost && parsed.algorithm.as_str() == "argon2id" && parsed.version == Some(Version::V0x13.into()))
}

impl<DB: Database> Type<DB> for PasswordHash
where
    String: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <String as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <String as Type<DB>>::compatible(ty)
    }
}

impl<DB: Database> Encode<DB> for PasswordHash
where
    for<'a> &'a str: Encode<DB>,
{
    fn encode_by_ref(&self, buf: &mut DB::ArgumentBuffer) -> std::result::Result<IsNull, BoxDynError> {
        <&str as Encode<DB>>::encode(&self.0, buf)
    }
}

impl<'r, DB: Database> Decode<'r, DB> for PasswordHash
where
    String: Decode<'r, DB>,
{
    fn decode(value: DB::ValueRef<'r>) -> std::result::Result<Self, BoxDynError> {
        Ok(Self(<String as Decode<'r, DB>>::decode(value)?))
    }
}

#[cfg(feature = "_backend")]
impl<DB: crate::Backend> crate::query::IntoExpr<DB> for PasswordHash
where
    String: crate::query::IntoExpr<DB>,
{
    fn into_expr(self) -> crate::query::Expr<DB> {
        self.0.into_expr()
    }
}
