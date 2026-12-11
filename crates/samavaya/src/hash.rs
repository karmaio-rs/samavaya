//! Password hashes: [`PasswordHash`], made and checked with bcrypt on karmaio's blocking pool,
//! so hashing never stalls a core (decision 0016).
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
//! Back the column with a `text` or `varchar(60)` column.

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};

use samavaya_db::encode::IsNull;
use samavaya_db::error::BoxDynError;
use samavaya_db::types::Type;
use samavaya_db::{Database, Decode, Encode};

use crate::error::{Error, Result};

/// bcrypt's cost: each step doubles the time a hash takes.
static ROUNDS: AtomicU32 = AtomicU32::new(12);

/// Sets bcrypt's cost for new hashes, 4 to 31; the default is 12. Tests can lower it.
///
/// # Panics
///
/// Panics if `rounds` is outside 4 to 31.
pub fn set_rounds(rounds: u32) {
    assert!((4..=31).contains(&rounds), "bcrypt's cost is 4 to 31");
    ROUNDS.store(rounds, Ordering::Relaxed);
}

/// A bcrypt password hash, as a model field stores it. Its `Debug` hides it, and it has no
/// `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// The hash, as stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hash's bcrypt cost.
    fn rounds(&self) -> Option<u32> {
        self.0.split('$').nth(2)?.parse().ok()
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash([redacted])")
    }
}

/// Hashes `password`.
///
/// # Errors
///
/// Returns an error if the password is longer than bcrypt's 72 bytes, or hashing fails.
pub async fn make(password: &str) -> Result<PasswordHash> {
    let password = password.to_owned();
    let rounds = ROUNDS.load(Ordering::Relaxed);
    let hashed = karmaio::runtime::spawn_blocking(move || bcrypt::non_truncating_hash(password, rounds))
        .await
        .map_err(|_| Error::other("password hashing stopped"))?
        .map_err(|error| Error::other(format!("couldn't hash the password: {error}")))?;
    Ok(PasswordHash(hashed))
}

/// Whether `password` matches `hash`.
pub async fn check(password: &str, hash: &PasswordHash) -> bool {
    let (password, hash) = (password.to_owned(), hash.0.clone());
    karmaio::runtime::spawn_blocking(move || bcrypt::verify(password, &hash).unwrap_or(false))
        .await
        .unwrap_or(false)
}

/// Whether `hash` was made with another cost than [`set_rounds`]'s, so it should be made again
/// the next time its password is checked.
pub fn needs_rehash(hash: &PasswordHash) -> bool {
    hash.rounds() != Some(ROUNDS.load(Ordering::Relaxed))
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

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl<DB: crate::Backend> crate::query::IntoExpr<DB> for PasswordHash
where
    String: crate::query::IntoExpr<DB>,
{
    fn into_expr(self) -> crate::query::Expr<DB> {
        self.0.into_expr()
    }
}
