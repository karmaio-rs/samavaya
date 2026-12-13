//! Encrypted columns: [`Encrypted<T>`], with AES-256-GCM under a key set once in code
//! (decision 0016).
//!
//! ```rust,ignore
//! use samavaya::crypt::{self, Encrypted, Key};
//!
//! crypt::set_key(Key::from_base64(&app_key)?, []);
//!
//! #[model]
//! pub struct User {
//!     pub id: i64,
//!     pub github_token: Option<Encrypted<String>>,
//! }
//!
//! update!(user { github_token: &token }).await?;
//! let token: &str = user.github_token.as_deref().map_or("", |t| t.as_str());
//! ```
//!
//! A value is serialized as JSON, then encrypted with a random 96-bit nonce. The column holds,
//! as base64 text, a version byte, the key's id (the first four bytes of its SHA-256), the
//! nonce, and the ciphertext with its tag. Back it with a `text` column: the length varies.
//!
//! Reads pick the key by its id, so [`set_key`] can list previous keys while rows are
//! re-encrypted: [`Encrypted::uses_previous_key`] finds them, and assigning such a value with
//! `update!` writes it again under the current key.
//!
//! Encrypted values can't be compared in queries, since each encryption differs; test them
//! with `is_null`, or look secrets up through a separate hash column.

use std::cell::RefCell;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use samavaya_db::encode::IsNull;
use samavaya_db::error::BoxDynError;
use samavaya_db::types::Type;
use samavaya_db::{Database, Decode, Encode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::global::{Cached, Global};

/// The format's version, the payload's first byte.
const VERSION: u8 = 1;
const KEY_ID: usize = 4;
const NONCE: usize = 12;

/// A 256-bit encryption key.
#[derive(Clone)]
pub struct Key([u8; 32]);

impl Key {
    /// The key with these bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The key whose bytes `text` encodes in standard base64, with or without a `base64:`
    /// prefix, as an `APP_KEY` holds it.
    ///
    /// # Errors
    ///
    /// Returns an error if `text` isn't base64 of 32 bytes.
    pub fn from_base64(text: &str) -> Result<Self> {
        let text = text.strip_prefix("base64:").unwrap_or(text);
        let bytes = STANDARD
            .decode(text)
            .map_err(|_| Error::other("an encryption key must be base64"))?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::other("an encryption key must be 32 bytes"))?;
        Ok(Self(bytes))
    }

    /// A new random key.
    ///
    /// # Panics
    ///
    /// Panics if the operating system can't provide random bytes.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
        Self(bytes)
    }

    /// The key's bytes in standard base64.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }

    fn id(&self) -> [u8; KEY_ID] {
        let digest = Sha256::digest(self.0);
        let mut id = [0; KEY_ID];
        id.copy_from_slice(&digest[..KEY_ID]);
        id
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key([redacted])")
    }
}

struct Cipher {
    id: [u8; KEY_ID],
    cipher: Aes256Gcm,
}

impl Cipher {
    fn new(key: &Key) -> Self {
        Self {
            id: key.id(),
            cipher: Aes256Gcm::new(&key.0.into()),
        }
    }
}

struct Keys {
    current: Cipher,
    previous: Vec<Cipher>,
}

thread_local! {
    static KEYS_CACHE: RefCell<Cached<Option<Arc<Keys>>>> = const { RefCell::new(Cached::new()) };
}

static KEYS: Global<Option<Arc<Keys>>, Option<Arc<Keys>>> = Global::new(None, &KEYS_CACHE, Clone::clone);

/// Sets the key that encrypts values, and the previous keys that still decrypt them, for the
/// whole process, replacing any set before. kavi calls it from its configuration.
pub fn set_key(key: Key, previous: impl IntoIterator<Item = Key>) {
    let keys = Keys {
        current: Cipher::new(&key),
        previous: previous.into_iter().map(|key| Cipher::new(&key)).collect(),
    };
    KEYS.update(|current| *current = Some(Arc::new(keys)));
}

/// The keys in this thread's copy, `KEYS.get()`.
fn keys(cached: &Option<Arc<Keys>>) -> std::result::Result<&Keys, BoxDynError> {
    cached
        .as_deref()
        .ok_or_else(|| "no encryption key is set: call `samavaya::crypt::set_key` first".into())
}

/// Encrypts `plaintext` under the current key, as the base64 text a column holds.
///
/// # Errors
///
/// Returns an error if no key is set.
pub fn encrypt(plaintext: &[u8]) -> std::result::Result<String, BoxDynError> {
    let cached = KEYS.get();
    let keys = keys(&cached)?;
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).map_err(|error| format!("no random bytes for a nonce: {error}"))?;
    let ciphertext = keys
        .current
        .cipher
        .encrypt(&Nonce::from(nonce), plaintext)
        .map_err(|_| "encryption failed")?;
    let mut payload = Vec::with_capacity(1 + KEY_ID + NONCE + ciphertext.len());
    payload.push(VERSION);
    payload.extend_from_slice(&keys.current.id);
    payload.extend_from_slice(&nonce);
    payload.extend_from_slice(&ciphertext);
    Ok(STANDARD.encode(payload))
}

/// Decrypts what [`encrypt`] wrote, and says whether a previous key did it.
///
/// # Errors
///
/// Returns an error if no key is set, the text isn't a payload, no key set has its id, or it
/// doesn't decrypt (it was changed, or written under another key with the same id).
pub fn decrypt(payload: &str) -> std::result::Result<(Vec<u8>, bool), BoxDynError> {
    let cached = KEYS.get();
    let keys = keys(&cached)?;
    let payload = STANDARD
        .decode(payload)
        .map_err(|_| "an encrypted value isn't base64")?;
    if payload.len() < 1 + KEY_ID + NONCE || payload[0] != VERSION {
        return Err("an encrypted value has an unknown format".into());
    }
    let (id, rest) = payload[1..].split_at(KEY_ID);
    let (nonce, ciphertext) = rest.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into().expect("split at the nonce's length");
    let (cipher, previous) = if keys.current.id == id {
        (&keys.current, false)
    } else {
        let cipher = keys
            .previous
            .iter()
            .find(|cipher| cipher.id == id)
            .ok_or("an encrypted value was written under a key that isn't set")?;
        (cipher, true)
    };
    let plaintext = cipher
        .cipher
        .decrypt(&Nonce::from(nonce), ciphertext)
        .map_err(|_| "an encrypted value doesn't decrypt: it was changed or written under another key")?;
    Ok((plaintext, previous))
}

/// A value stored encrypted, decrypted when read: a model field such as
/// `Option<Encrypted<String>>`. It reads like the value (`Deref`); its `Debug` hides it, and it
/// has no `Serialize`, so a model that derives it skips the field.
#[derive(Clone)]
pub struct Encrypted<T> {
    value: T,
    previous: bool,
}

impl<T> Encrypted<T> {
    /// `value`, to be encrypted under the current key when written.
    pub fn new(value: T) -> Self {
        Self { value, previous: false }
    }

    /// The value.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Whether the stored value was encrypted under a previous key, so writing it again would
    /// re-encrypt it under the current one.
    pub fn uses_previous_key(&self) -> bool {
        self.previous
    }
}

impl<T> Deref for Encrypted<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Encrypted<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

/// Equal when the values are, and both are under the current key or both aren't, so that
/// assigning a value read under a previous key counts as a change.
impl<T: PartialEq> PartialEq for Encrypted<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value && self.previous == other.previous
    }
}

impl<T> fmt::Debug for Encrypted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Encrypted([redacted])")
    }
}

impl<T, DB: Database> Type<DB> for Encrypted<T>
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

impl<T: Serialize, DB: Database> Encode<DB> for Encrypted<T>
where
    String: Encode<DB>,
{
    fn encode_by_ref(&self, buf: &mut DB::ArgumentBuffer) -> std::result::Result<IsNull, BoxDynError> {
        let plaintext = serde_json::to_vec(&self.value)?;
        <String as Encode<DB>>::encode(encrypt(&plaintext)?, buf)
    }
}

impl<'r, T: DeserializeOwned, DB: Database> Decode<'r, DB> for Encrypted<T>
where
    &'r str: Decode<'r, DB>,
{
    fn decode(value: DB::ValueRef<'r>) -> std::result::Result<Self, BoxDynError> {
        let (plaintext, previous) = decrypt(<&'r str as Decode<'r, DB>>::decode(value)?)?;
        Ok(Self {
            value: serde_json::from_slice(&plaintext)?,
            previous,
        })
    }
}

#[cfg(feature = "_backend")]
mod model {
    use serde::Serialize;

    use super::Encrypted;
    use crate::backend::Backend;
    use crate::model::FieldValue;
    use crate::query::{Expr, IntoExpr};
    use crate::sql::{Value, ast};

    /// Encrypted when the statement binds it.
    impl<T, DB> IntoExpr<DB> for Encrypted<T>
    where
        T: Serialize + 'static,
        DB: Backend,
        Encrypted<T>: samavaya_db::Encode<DB> + samavaya_db::types::Type<DB>,
    {
        fn into_expr(self) -> Expr<DB> {
            Expr(ast::Expr::Value(Value::new(self)))
        }
    }

    /// `create!` and `update!` take the plain value.
    impl<T> FieldValue<Encrypted<T>> for T {
        fn into_field(self) -> Encrypted<T> {
            Encrypted::new(self)
        }
    }

    impl<T: Clone> FieldValue<Encrypted<T>> for &T {
        fn into_field(self) -> Encrypted<T> {
            Encrypted::new(self.clone())
        }
    }

    impl<T> FieldValue<Option<Encrypted<T>>> for T {
        fn into_field(self) -> Option<Encrypted<T>> {
            Some(Encrypted::new(self))
        }
    }

    impl<T: Clone> FieldValue<Option<Encrypted<T>>> for &T {
        fn into_field(self) -> Option<Encrypted<T>> {
            Some(Encrypted::new(self.clone()))
        }
    }

    impl FieldValue<Encrypted<String>> for &str {
        fn into_field(self) -> Encrypted<String> {
            Encrypted::new(self.to_owned())
        }
    }

    impl FieldValue<Option<Encrypted<String>>> for &str {
        fn into_field(self) -> Option<Encrypted<String>> {
            Some(Encrypted::new(self.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_and_rotate_keys() {
        let old = Key::generate();
        set_key(old.clone(), []);
        let written = encrypt(b"secret").unwrap();
        assert_ne!(
            encrypt(b"secret").unwrap(),
            written,
            "each encryption has its own nonce"
        );
        assert_eq!(decrypt(&written).unwrap(), (b"secret".to_vec(), false));

        // Under a new key the old value still decrypts, flagged as using a previous key.
        set_key(Key::generate(), [old]);
        assert_eq!(decrypt(&written).unwrap(), (b"secret".to_vec(), true));

        // Changing a byte, or dropping the old key, fails.
        let mut bytes = STANDARD.decode(&written).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(decrypt(&STANDARD.encode(bytes)).is_err());
        set_key(Key::generate(), []);
        assert!(decrypt(&written).is_err());
    }

    #[test]
    fn keys_read_base64() {
        let key = Key::generate();
        let text = format!("base64:{}", key.to_base64());
        assert_eq!(Key::from_base64(&text).unwrap().0, key.0);
        assert!(Key::from_base64("c2hvcnQ=").is_err());
    }
}
