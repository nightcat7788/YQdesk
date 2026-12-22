//! Request authentication: the four signed headers on every authenticated
//! route, the per-source wrong-code limit on the challenge route, and the
//! registration code's Argon2id hashing.
//!
//! Everything here that can reject a request answers with the same constant
//! 401 (`api::unauthorized`) — a wrong registration code, an unknown key, a
//! stale timestamp and a replayed nonce are indistinguishable on the wire
//! (Review Focus 7).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use argon2::{Algorithm, Argon2, Params, PasswordHasher, PasswordVerifier, Version};
use axum::extract::Request;
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts};
use axum::http::request::Parts;
use axum::response::Response;
use iroh::PublicKey;
use yq_core::directory::{REGISTRATION_CODE_HEADER, SignedHeaders, verify_headers};

use crate::api::{
    ApiState, WRONG_CODE_MAX_FAILURES, WRONG_CODE_WINDOW, internal, read_body, unauthorized,
    unix_ms,
};
use crate::db::DeviceRecord;

/// The 31-character table without easily confused characters (the same one
/// the app's temporary codes use).
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A generated registration code is 16 characters long.
const CODE_LEN: usize = 16;

/// Why hashing a registration code can fail.
#[derive(Debug, thiserror::Error)]
pub enum ArgonError {
    #[error("argon2: {0}")]
    Params(#[from] argon2::Error),
    #[error("password hash: {0}")]
    Hash(#[from] argon2::password_hash::Error),
}

/// The Argon2id parameters for the registration code (RFC 9106's second
/// recommended option, the plan's choice for every password record).
fn argon2_params() -> Result<Params, ArgonError> {
    Ok(Params::new(19_456, 2, 1, Some(32))?)
}

/// Hashes a registration code into a PHC string with a fresh random salt —
/// the only form the database ever stores.
pub fn hash_registration_code(code: &str) -> Result<String, ArgonError> {
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params()?);
    Ok(argon.hash_password(code.as_bytes())?.to_string())
}

/// `true` when the stored PHC string is well-formed and `code` verifies
/// against it. A malformed stored hash answers `false` — it can only be the
/// server's own data, never something a client sent.
pub fn verify_registration_code(hash: &str, code: &str) -> bool {
    let Ok(params) = argon2_params() else {
        return false;
    };
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .verify_password(code.as_bytes(), hash)
        .is_ok()
}

/// Generates a 16-character registration code from the unconfusable table.
pub fn generate_registration_code() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; CODE_LEN];
    getrandom::getrandom(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|b| CODE_ALPHABET[(*b as usize) % CODE_ALPHABET.len()] as char)
        .collect())
}

/// Wrong registration codes per source IP, counted in memory: after
/// [`WRONG_CODE_MAX_FAILURES`] failures inside [`WRONG_CODE_WINDOW`] the
/// source is locked for the rest of that window (and the Argon2id check is
/// skipped, so locking costs nothing). Deliberately not persisted — the plan
/// keeps the server-side count in memory.
pub struct WrongCodeLimiter {
    entries: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

impl WrongCodeLimiter {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// `true` while the source may present a code. Expired windows are
    /// pruned on the way in, so the table stays bounded.
    pub fn allows(&self, source: IpAddr, now: Instant) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, (_, start)| now.duration_since(*start) < WRONG_CODE_WINDOW);
        match entries.get(&source) {
            Some((count, _)) => *count < WRONG_CODE_MAX_FAILURES,
            None => true,
        }
    }

    /// Records one wrong code for the source; a failure after the window has
    /// passed starts a fresh window.
    pub fn record_failure(&self, source: IpAddr, now: Instant) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = !matches!(
            entries.get(&source),
            Some((_, start)) if now.duration_since(*start) < WRONG_CODE_WINDOW
        );
        if fresh {
            entries.insert(source, (1, now));
        } else if let Some((count, _)) = entries.get_mut(&source) {
            *count += 1;
        }
    }
}

impl Default for WrongCodeLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// The challenge route's guard: refuses a source that is locked for wrong
/// codes, then checks the `X-YQ-Reg` header against the stored Argon2id
/// hash. A missing, wrong or over-limit credential is the same constant 401.
pub struct RegistrationGuard;

impl FromRequestParts<ApiState> for RegistrationGuard {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Response> {
        let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
            // Only possible when the service was built without connect info;
            // `run_api` always builds it with.
            return Err(internal());
        };
        let source = peer.ip();
        let now = Instant::now();
        if !state.wrong_codes.allows(source, now) {
            return Err(unauthorized());
        }
        let code = parts
            .headers
            .get(REGISTRATION_CODE_HEADER)
            .and_then(|value| value.to_str().ok());
        let checked = match code {
            Some(code) => state.db.registration_hash_matches(code),
            None => false,
        };
        if !checked {
            state.wrong_codes.record_failure(source, now);
            return Err(unauthorized());
        }
        Ok(Self)
    }
}

/// An authenticated request: the four signed headers verified against the
/// key they name, the raw body bytes (the signature covers them), and the
/// registered device behind the key. Every failure is the same 401.
pub struct Signed {
    pub device: DeviceRecord,
    /// The raw body bytes; handlers parse their JSON out of these so the
    /// signature keeps covering exactly what was sent.
    pub body: axum::body::Bytes,
}

impl FromRequest<ApiState> for Signed {
    type Rejection = Response;

    async fn from_request(req: Request, state: &ApiState) -> Result<Self, Response> {
        let (parts, body) = req.into_parts();
        let bytes = read_body(body).await?;
        let Ok((public, headers)) = parse_signed_headers(&parts) else {
            return Err(unauthorized());
        };
        // An unknown key is refused before the nonce cache is ever
        // consulted: a flood of unregistered keys must not grow it, and the
        // answer is the same constant 401 a bad signature would give (no
        // existence oracle — telling registered from unregistered needs the
        // private key).
        let device = match state.db.device_by_key(public.as_bytes()) {
            Ok(Some(device)) => device,
            Ok(None) => return Err(unauthorized()),
            Err(_) => return Err(internal()),
        };
        if verify_headers(
            &public,
            &headers,
            parts.method.as_str(),
            parts.uri.path(),
            &bytes,
            unix_ms(),
            &state.nonces,
        )
        .is_err()
        {
            return Err(unauthorized());
        }
        Ok(Signed {
            device,
            body: bytes,
        })
    }
}

/// The four `X-YQ-*` headers as [`SignedHeaders`], with the key they name
/// parsed. Any missing header or unparsable value is an error — the caller
/// answers it with the constant 401.
pub(crate) fn parse_signed_headers(parts: &Parts) -> Result<(PublicKey, SignedHeaders), ()> {
    let id = header(parts, "X-YQ-Id").ok_or(())?;
    let ts = header(parts, "X-YQ-Ts").ok_or(())?;
    let nonce_b64 = header(parts, "X-YQ-Nonce").ok_or(())?;
    let signature_b64 = header(parts, "X-YQ-Sig").ok_or(())?;
    let ts_unix_ms: u64 = ts.parse().map_err(|_| ())?;
    let public: PublicKey = id.parse().map_err(|_| ())?;
    Ok((
        public,
        SignedHeaders {
            id: id.to_string(),
            ts_unix_ms,
            nonce_b64: nonce_b64.to_string(),
            signature_b64: signature_b64.to_string(),
        },
    ))
}

fn header<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    #[test]
    fn ten_failures_lock_the_source_until_the_window_resets() {
        let limiter = WrongCodeLimiter::new();
        let source = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let start = Instant::now();
        for _ in 0..WRONG_CODE_MAX_FAILURES {
            assert!(
                limiter.allows(source, start),
                "the source must be open below the limit"
            );
            limiter.record_failure(source, start);
        }
        // At the limit: locked for the rest of the window, Argon2id skipped.
        assert!(!limiter.allows(source, start));
        limiter.record_failure(source, start);
        assert!(!limiter.allows(source, start));
        assert!(
            !limiter.allows(source, start + WRONG_CODE_WINDOW - Duration::from_millis(1)),
            "still inside the window"
        );
        // The window has passed: the same source is open again.
        assert!(limiter.allows(source, start + WRONG_CODE_WINDOW));
    }

    #[test]
    fn one_source_failures_do_not_lock_another() {
        let limiter = WrongCodeLimiter::new();
        let locked = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let other = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
        let start = Instant::now();
        for _ in 0..WRONG_CODE_MAX_FAILURES {
            limiter.record_failure(locked, start);
        }
        assert!(!limiter.allows(locked, start));
        assert!(limiter.allows(other, start), "another source stays open");
    }

    #[test]
    fn generated_registration_codes_use_the_unconfusable_table() {
        for _ in 0..16 {
            let code = generate_registration_code().expect("generate");
            assert_eq!(code.len(), CODE_LEN);
            assert!(
                code.bytes().all(|b| CODE_ALPHABET.contains(&b)),
                "generated codes stay on the table"
            );
        }
    }

    #[test]
    fn a_hashed_code_verifies_itself_and_not_another() {
        let hash = hash_registration_code("a-test-code").expect("hash");
        assert!(
            hash.starts_with("$argon2id$"),
            "the PHC string names the algorithm"
        );
        assert!(verify_registration_code(&hash, "a-test-code"));
        assert!(!verify_registration_code(&hash, "another"));
    }
}
