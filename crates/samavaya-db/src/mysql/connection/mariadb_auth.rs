//! MariaDB's elliptic-curve authentication: `client_ed25519` and `parsec`.
//!
//! Not in samavaya. Written from MariaDB Connector/C (`plugins/auth/ed25519.c`, `plugins/auth/parsec.c`)
//! and MariaDB's plugin documentation.
//!
//! Both sign a server challenge with Ed25519:
//!
//! - `client_ed25519` (MariaDB 10.1.22+) uses the SHA-512 of the password itself as the expanded
//!   secret key, as `crypto_sign_keypair` in MariaDB's ref10 code does, and signs the 32-byte
//!   server nonce. The response is the 64-byte signature.
//! - `parsec` (MariaDB 11.6+) first asks for a salt: the client answers the server's nonce with an
//!   empty packet, and the server replies `'P'`, an iteration factor and an 18-byte salt. The key
//!   seed is PBKDF2-HMAC-SHA512 of the password, `1024 << factor` iterations, 32 bytes. The client
//!   signs `server nonce || client nonce` with standard Ed25519 and answers with
//!   `client nonce || signature`, 96 bytes.

use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::scalar::{Scalar, clamp_integer};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha512};

use crate::error::Error;

/// The length of the server's challenge for both plugins.
pub(super) const NONCE_LEN: usize = 32;

/// The salt length in a `parsec` ext-salt packet.
const PARSEC_SALT_LEN: usize = 18;

/// The largest iteration factor the client accepts: 2^30 iterations.
const PARSEC_MAX_FACTOR: u8 = 20;

/// Answers a `client_ed25519` challenge: the 64-byte signature of the server nonce.
pub(super) fn ed25519_response(password: &str, nonce: &[u8]) -> Result<Vec<u8>, Error> {
    Ok(sign(password.as_bytes(), nonce).to_vec())
}

/// Answers a `parsec` ext-salt packet: the client nonce, then the signature of both nonces.
pub(super) fn parsec_response(password: &str, server_nonce: &[u8], ext_salt: &[u8]) -> Result<Vec<u8>, Error> {
    if server_nonce.len() != NONCE_LEN {
        return Err(err_protocol!(
            "parsec: expected a {NONCE_LEN}-byte server nonce, got {} bytes",
            server_nonce.len()
        ));
    }

    let [b'P', factor, salt @ ..] = ext_salt else {
        return Err(err_protocol!("parsec: malformed ext-salt packet"));
    };
    if salt.len() != PARSEC_SALT_LEN {
        return Err(err_protocol!(
            "parsec: expected a {PARSEC_SALT_LEN}-byte salt, got {} bytes",
            salt.len()
        ));
    }
    if *factor > PARSEC_MAX_FACTOR {
        return Err(err_protocol!("parsec: iteration factor {factor} is too large"));
    }

    let seed = pbkdf2_sha512(password.as_bytes(), salt, 1024 << factor);
    let mut client_nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut client_nonce).map_err(Error::protocol)?;

    let mut message = Vec::with_capacity(2 * NONCE_LEN);
    message.extend_from_slice(server_nonce);
    message.extend_from_slice(&client_nonce);

    let mut response = Vec::with_capacity(NONCE_LEN + 64);
    response.extend_from_slice(&client_nonce);
    response.extend_from_slice(&sign(&seed, &message));
    Ok(response)
}

/// Signs `message` with the Ed25519 key whose expanded secret is `SHA-512(secret)`.
///
/// With a 32-byte `secret` this is standard Ed25519 signing with `secret` as the seed;
/// `client_ed25519` passes the password itself, of any length.
fn sign(secret: &[u8], message: &[u8]) -> [u8; 64] {
    let expanded = sha512(&[secret]);
    let mut lower = [0; 32];
    lower.copy_from_slice(&expanded[..32]);
    let a = Scalar::from_bytes_mod_order(clamp_integer(lower));
    let public = EdwardsPoint::mul_base(&a).compress();

    let r = scalar_from_hash(&[&expanded[32..], message]);
    let big_r = EdwardsPoint::mul_base(&r).compress();
    let k = scalar_from_hash(&[big_r.as_bytes(), public.as_bytes(), message]);
    let s = k * a + r;

    let mut signature = [0; 64];
    signature[..32].copy_from_slice(big_r.as_bytes());
    signature[32..].copy_from_slice(s.as_bytes());
    signature
}

fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0; 64];
    out.copy_from_slice(&hasher.finalize());
    out
}

fn scalar_from_hash(parts: &[&[u8]]) -> Scalar {
    Scalar::from_bytes_mod_order_wide(&sha512(parts))
}

/// PBKDF2-HMAC-SHA512 with a 32-byte output, which needs only the first block.
fn pbkdf2_sha512(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mac = Hmac::<Sha512>::new_from_slice(password).expect("HMAC accepts keys of any length");

    let mut block = mac.clone();
    block.update(salt);
    block.update(&1_u32.to_be_bytes());
    let mut u = block.finalize().into_bytes();
    let mut t = u;

    for _ in 1..iterations {
        let mut next = mac.clone();
        next.update(&u);
        u = next.finalize().into_bytes();
        for (t, u) in t.iter_mut().zip(u.iter()) {
            *t ^= u;
        }
    }

    let mut out = [0; 32];
    out.copy_from_slice(&t[..32]);
    out
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use curve25519_dalek::edwards::CompressedEdwardsY;

    use super::*;

    fn public_key(secret: &[u8]) -> [u8; 32] {
        let expanded = sha512(&[secret]);
        let mut lower = [0; 32];
        lower.copy_from_slice(&expanded[..32]);
        EdwardsPoint::mul_base_clamped(lower).compress().to_bytes()
    }

    /// Checks `signature` the way a server does: `s·B == R + H(R || A || M)·A`.
    fn verifies(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
        let a = CompressedEdwardsY(*public).decompress().expect("public key");
        let r = CompressedEdwardsY(signature[..32].try_into().expect("R"))
            .decompress()
            .expect("R");
        let s = Scalar::from_canonical_bytes(signature[32..].try_into().expect("s")).expect("canonical s");
        let k = scalar_from_hash(&[&signature[..32], public, message]);
        EdwardsPoint::mul_base(&s) == r + k * a
    }

    #[test]
    fn ed25519_public_key_matches_mariadb() {
        // `SELECT ed25519_password("secret")`, from MariaDB's ed25519 plugin documentation.
        let expected = "ZIgUREUg5PVgQ6LskhXmO+eZLS0nC8be6HPjYWR4YJY";
        assert_eq!(STANDARD_NO_PAD.encode(public_key(b"secret")), expected);
    }

    #[test]
    fn ed25519_response_signs_the_nonce() {
        let nonce = [7_u8; NONCE_LEN];
        let response = ed25519_response("secret", &nonce).expect("response");
        let signature: [u8; 64] = response.as_slice().try_into().expect("64 bytes");
        assert!(verifies(&public_key(b"secret"), &nonce, &signature));
        assert!(!verifies(&public_key(b"wrong"), &nonce, &signature));
    }

    #[test]
    fn pbkdf2_sha512_matches_published_vectors() {
        // PBKDF2-HMAC-SHA512 test vectors (password "password", salt "salt"), first 32 bytes.
        assert_eq!(
            crate::io::hex_encode(&pbkdf2_sha512(b"password", b"salt", 1)),
            "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252"
        );
        assert_eq!(
            crate::io::hex_encode(&pbkdf2_sha512(b"password", b"salt", 2)),
            "e1d9c16aa681708a45f5c7c4e215ceb66e011a2e9f0040713f18aefdb866d53c"
        );
    }

    #[test]
    fn parsec_response_signs_both_nonces() {
        let server_nonce = [3_u8; NONCE_LEN];
        let mut ext_salt = vec![b'P', 0];
        ext_salt.extend_from_slice(&[9; PARSEC_SALT_LEN]);

        let response = parsec_response("secret", &server_nonce, &ext_salt).expect("response");
        assert_eq!(response.len(), NONCE_LEN + 64);

        let seed = pbkdf2_sha512(b"secret", &[9; PARSEC_SALT_LEN], 1024);
        let mut message = server_nonce.to_vec();
        message.extend_from_slice(&response[..NONCE_LEN]);
        let signature: [u8; 64] = response[NONCE_LEN..].try_into().expect("64 bytes");
        assert!(verifies(&public_key(&seed), &message, &signature));
    }

    #[test]
    fn parsec_rejects_malformed_salt_packets() {
        let nonce = [0_u8; NONCE_LEN];
        assert!(parsec_response("secret", &nonce, b"X\x00").is_err());
        assert!(parsec_response("secret", &nonce, &[b'P', 0, 1, 2]).is_err());

        let mut too_slow = vec![b'P', PARSEC_MAX_FACTOR + 1];
        too_slow.extend_from_slice(&[0; PARSEC_SALT_LEN]);
        assert!(parsec_response("secret", &nonce, &too_slow).is_err());
    }
}
