//! Password authentication primitives: Argon2id password records, and the
//! challenge/proof construction that proves a verification code or the fixed
//! password without ever sending the password itself.
//!
//! The proof is an HMAC-SHA256 over the challenge transcript, keyed with the
//! Argon2id derivation of the password under the record's salt (ruling
//! R-2A-1). It is a challenge inside the already-authenticated transport
//! session, not a PAKE: an eavesdropper who records a proof cannot verify
//! password guesses offline, because every proof binds the fresh server
//! nonce, the client's nonce, and both ends' node identities.

use argon2::{Algorithm, Argon2, Params, Version};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use iroh::EndpointId;

/// Domain separator prefixed to every proof transcript, so a transcript from
/// another protocol can never verify here.
pub const PROOF_DOMAIN: &[u8] = b"yqdesk-auth1";

/// The fixed access password's minimum length (ruling R-2A-6): a weak fixed
/// password would be guessed offline, attempt by attempt, on an impersonated
/// machine. The temporary verification code has no length policy here — the
/// UI owns that one.
pub const FIXED_PASSWORD_MIN_LEN: usize = 12;

/// Argon2id parameters: RFC 9106's second recommended profile (m = 19456 KiB,
/// t = 2, p = 1, 32-byte output). One derivation takes a few dozen
/// milliseconds on the reference machine, well inside the 500 ms session
/// budget; Task 14's benchmark measures it for real.
pub fn argon2_params() -> argon2::Params {
    Params::new(19456, 2, 1, Some(32)).expect("the constant Argon2id profile is valid")
}

/// A stored password: 16 random bytes of salt plus the Argon2id hash of the
/// password under that salt. `Serialize`/`Deserialize` exist only for the
/// settings storage (plan Task 3); the `Debug` impl below is hand-written so
/// the hash never reaches a log line. No `PartialEq`/`Eq`: a derived
/// comparison over the hash is not constant-time (it leaks where the first
/// differing byte sits — Task 2's review). To compare records, re-verify the
/// password through [`PasswordRecord::verify`] or compare the public salt.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasswordRecord {
    pub salt: [u8; 16],
    pub hash: [u8; 32],
}

impl PasswordRecord {
    /// Random 16-byte salt + Argon2id(password, salt). This constructor is
    /// for the temporary verification code; the code's length policy belongs
    /// to the UI, so no length check happens here.
    pub fn new(password: &str) -> Result<PasswordRecord, AuthError> {
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(AuthError::Random)?;
        Ok(Self {
            salt,
            hash: derive(password, &salt)?,
        })
    }

    /// The fixed access password's record: anything shorter than
    /// [`FIXED_PASSWORD_MIN_LEN`] is refused with [`AuthError::TooShort`].
    /// Only a user-facing caller decides to use this constructor; the
    /// temporary code does not.
    pub fn new_fixed(password: &str) -> Result<PasswordRecord, AuthError> {
        if password.chars().count() < FIXED_PASSWORD_MIN_LEN {
            return Err(AuthError::TooShort);
        }
        Self::new(password)
    }

    /// Local self-check when setting a password (never on the online path):
    /// re-derive under the record's salt and compare in constant time.
    pub fn verify(&self, password: &str) -> bool {
        match derive(password, &self.salt) {
            Ok(hash) => constant_time_eq(&hash, &self.hash),
            Err(_) => false,
        }
    }
}

/// Hand-written `Debug`: a derived `Debug` would print the hash — a
/// password-equivalent secret — into any log that ever dumps a record or a
/// struct containing one.
impl std::fmt::Debug for PasswordRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordRecord")
            .field("salt", &self.salt)
            .field("hash", &"<redacted>")
            .finish()
    }
}

/// Argon2id(code, salt) — the controller derives this fresh for every
/// challenge; the controlled side derives it for every verification.
pub fn proof_key(code: &str, salt: &[u8; 16]) -> Result<[u8; 32], AuthError> {
    derive(code, salt)
}

/// HMAC-SHA256(key, PROOF_DOMAIN || salt || server_nonce || client_nonce
/// || controller_id_json || controlled_id_json). Binding both ends' node
/// identities means a proof recorded on one session cannot be replayed on
/// another (ruling R-2A-1).
pub fn compute_proof(
    key: &[u8; 32],
    salt: &[u8; 16],
    server_nonce: &[u8; 32],
    client_nonce: &[u8; 16],
    controller: &EndpointId,
    controlled: &EndpointId,
) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(&proof_message(
        salt,
        server_nonce,
        client_nonce,
        controller,
        controlled,
    ));
    let mut tag = [0u8; 32];
    tag.copy_from_slice(mac.finalize().into_bytes().as_slice());
    tag
}

/// Constant-time comparison of `compute_proof(key, ...)` against `proof`,
/// through HMAC's own verify path — never a plain `==` on a tag.
pub fn verify_proof(
    key: &[u8; 32],
    salt: &[u8; 16],
    server_nonce: &[u8; 32],
    client_nonce: &[u8; 16],
    controller: &EndpointId,
    controlled: &EndpointId,
    proof: &[u8; 32],
) -> bool {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(&proof_message(
        salt,
        server_nonce,
        client_nonce,
        controller,
        controlled,
    ));
    mac.verify_slice(proof).is_ok()
}

/// Everything that can go wrong creating a record or deriving a proof key.
/// None of the variants ever carries password material.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("argon2: {0}")]
    Argon(String),
    #[error("random source: {0}")]
    Random(getrandom::Error),
    #[error("password must be at least {FIXED_PASSWORD_MIN_LEN} characters")]
    TooShort,
}

/// Argon2id(password, salt) with [`argon2_params`].
fn derive(password: &str, salt: &[u8; 16]) -> Result<[u8; 32], AuthError> {
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params());
    let mut hash = [0u8; 32];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut hash)
        .map_err(|e| AuthError::Argon(e.to_string()))?;
    Ok(hash)
}

/// The proof transcript: PROOF_DOMAIN || salt || server_nonce ||
/// client_nonce || controller id JSON || controlled id JSON.
fn proof_message(
    salt: &[u8; 16],
    server_nonce: &[u8; 32],
    client_nonce: &[u8; 16],
    controller: &EndpointId,
    controlled: &EndpointId,
) -> Vec<u8> {
    let mut message = Vec::new();
    message.extend_from_slice(PROOF_DOMAIN);
    message.extend_from_slice(salt);
    message.extend_from_slice(server_nonce);
    message.extend_from_slice(client_nonce);
    for id in [controller, controlled] {
        message.extend_from_slice(super::id_json(id).as_bytes());
    }
    message
}

/// Equality over derived hashes whose running time does not depend on where
/// the first differing byte sits (the `subtle` ConstantTimeEq construction).
/// The proof path uses HMAC's `verify_slice` instead.
fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use iroh::EndpointId;

    use super::*;

    /// A deterministic node id for tests.
    fn test_id(byte: u8) -> EndpointId {
        iroh::SecretKey::from([byte; 32]).public()
    }

    #[test]
    fn a_record_verifies_its_password_and_rejects_others() {
        let record = PasswordRecord::new("correct horse battery staple").unwrap();
        assert!(record.verify("correct horse battery staple"));
        assert!(!record.verify("correct horse battery staplr"));
        assert!(!record.verify(""));

        // A fresh record draws a fresh random salt, so two records for the
        // same password share no bytes.
        let again = PasswordRecord::new("correct horse battery staple").unwrap();
        assert_ne!(record.salt, again.salt);
        assert_ne!(record.hash, again.hash);
    }

    #[test]
    fn the_proof_matches_only_the_right_inputs() {
        let controller = test_id(1);
        let controlled = test_id(2);
        let key = proof_key("48291305", &[9u8; 16]).unwrap();
        let proof = compute_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
        );
        assert!(verify_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
            &proof
        ));

        // Changing the salt, either nonce, or either end's id breaks it.
        assert!(!verify_proof(
            &key,
            &[8u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
            &proof
        ));
        assert!(!verify_proof(
            &key,
            &[9u8; 16],
            &[4u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
            &proof
        ));
        assert!(!verify_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[6u8; 16],
            &controller,
            &controlled,
            &proof
        ));
        assert!(!verify_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &test_id(9),
            &controlled,
            &proof
        ));
        assert!(!verify_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &test_id(9),
            &proof
        ));

        // A tampered proof fails too.
        let mut flipped = proof;
        flipped[0] ^= 0x80;
        assert!(!verify_proof(
            &key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
            &flipped
        ));

        // The salt feeds the key, not only the transcript: a key derived from
        // another salt cannot verify this proof.
        let other_key = proof_key("48291305", &[8u8; 16]).unwrap();
        assert!(!verify_proof(
            &other_key,
            &[9u8; 16],
            &[3u8; 32],
            &[5u8; 16],
            &controller,
            &controlled,
            &proof
        ));
    }

    #[test]
    fn the_record_debug_redacts_the_hash() {
        // Constructed by hand so every hash byte is known and none of them
        // may show up in the Debug output.
        let record = PasswordRecord {
            salt: [13u8; 16],
            hash: [7u8; 32],
        };
        let text = format!("{record:?}");
        assert!(text.contains("<redacted>"), "hash not redacted: {text}");
        assert!(!text.contains('7'), "a hash byte leaked into Debug: {text}");
        // The salt is public (it travels on the wire) and stays printable.
        assert!(text.contains("13"));
    }

    #[test]
    fn a_fixed_password_below_twelve_is_refused() {
        assert!(matches!(
            PasswordRecord::new_fixed("short12char"),
            Err(AuthError::TooShort)
        ));
        // Exactly twelve characters is accepted.
        assert!(PasswordRecord::new_fixed("abcdefghijkl").is_ok());
        // The temporary code's record has no length policy: eight characters
        // (the app's code length) is fine.
        assert!(PasswordRecord::new("code1234").is_ok());
    }
}
