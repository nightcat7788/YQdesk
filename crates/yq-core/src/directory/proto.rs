//! Directory wire types and the signed-header protocol shared with the
//! server.
//!
//! Every authenticated request carries four headers — `X-YQ-Id` (the public
//! key id string), `X-YQ-Ts` (unix ms), `X-YQ-Nonce` (base64 of 16 bytes) and
//! `X-YQ-Sig` — over `domain || METHOD || path || sha256(body) || ts ||
//! nonce`, where the domain is [`SIGN_DOMAIN`]. Register is no exception: its
//! POST carries the same four headers, with the challenge bytes as the signed
//! body (ruling R-2A-10). [`verify_headers`] is the server's single entry
//! point: the time window, the one-time nonces and the signature itself are
//! all checked there.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh::{EndpointAddr, PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SIGN_DOMAIN;

/// The registration code rides the challenge request in this header
/// (`X-YQ-Reg`); the body stays public-key-only. A wrong code and an unknown
/// public key return the same error from the server (ruling R-2A-4).
pub const REGISTRATION_CODE_HEADER: &str = "X-YQ-Reg";

/// Widest timestamp difference, in milliseconds, [`verify_headers`] still
/// accepts: ±30 s around the server's now.
const TIME_WINDOW_MS: u64 = 30_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeRequest {
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeReply {
    pub challenge_b64: String,
    pub expires_unix_ms: u64,
}

/// The signature is not here: the register POST carries the four signed
/// headers (ruling R-2A-10), and the signature covers the challenge bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub public_key: String,
    pub name: String,
    pub platform: String,
    pub challenge_b64: String,
}

/// Nine digits, as text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterReply {
    pub short_id: String,
}

/// The heartbeat is the same call, every 30 s.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishRequest {
    pub endpoint_addr: EndpointAddr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupReply {
    pub public_key: String,
    pub short_id: String,
    pub name: String,
    pub online: bool,
    pub endpoint_addr: Option<EndpointAddr>,
    pub last_seen_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRow {
    pub short_id: String,
    pub name: String,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicesReply {
    pub devices: Vec<DeviceRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayReply {
    pub relay_url: Option<String>,
}

/// The four signature headers as one struct: `X-YQ-Id` (`id`), `X-YQ-Ts`
/// (`ts_unix_ms`), `X-YQ-Nonce` (`nonce_b64`) and `X-YQ-Sig`
/// (`signature_b64`).
#[derive(Debug, Clone)]
pub struct SignedHeaders {
    pub id: String,
    pub ts_unix_ms: u64,
    pub nonce_b64: String,
    pub signature_b64: String,
}

/// `domain || METHOD || path || sha256(body) || ts || nonce` — the bytes one
/// signature covers. The register POST signs this same input, with the
/// challenge bytes as the body.
pub fn signature_input(
    method: &str,
    path: &str,
    body: &[u8],
    ts_unix_ms: u64,
    nonce_b64: &str,
) -> Vec<u8> {
    let mut input = SIGN_DOMAIN.to_vec();
    input.extend_from_slice(method.as_bytes());
    input.extend_from_slice(path.as_bytes());
    input.extend_from_slice(&Sha256::digest(body));
    input.extend_from_slice(&ts_unix_ms.to_be_bytes());
    input.extend_from_slice(nonce_b64.as_bytes());
    input
}

/// Signs the request with the given fresh nonce and stamps the caller's id
/// into the header set.
pub fn sign_headers(
    secret: &SecretKey,
    method: &str,
    path: &str,
    body: &[u8],
    now_unix_ms: u64,
    nonce: &[u8; 16],
) -> SignedHeaders {
    let nonce_b64 = STANDARD.encode(nonce);
    let signature = secret.sign(&signature_input(
        method,
        path,
        body,
        now_unix_ms,
        &nonce_b64,
    ));
    SignedHeaders {
        id: secret.public().to_string(),
        ts_unix_ms: now_unix_ms,
        nonce_b64,
        signature_b64: STANDARD.encode(signature.to_bytes()),
    }
}

/// Why [`verify_headers`] rejected a request: one variant per check.
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("timestamp outside the ±30 s window")]
    TimeWindow,
    #[error("nonce already used")]
    NonceReplay,
    #[error("signature: {0}")]
    Signature(String),
}

/// One-time nonces per signer id, with a time-to-live. The server owns one;
/// every accepted request records its nonce here and a replayed one is
/// rejected while its entry lives.
#[derive(Debug)]
pub struct NonceCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, Vec<(String, Instant)>>>,
}

impl NonceCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Records `nonce_b64` for `id` and reports whether it is fresh
    /// (`true` = first use, `false` = already seen inside the TTL).
    /// Expired entries are pruned on the way in.
    pub fn insert_and_check(&self, id: &str, nonce_b64: &str) -> bool {
        let now = Instant::now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seen = entries.entry(id.to_string()).or_default();
        seen.retain(|(_, stamped)| now.duration_since(*stamped) < self.ttl);
        if seen.iter().any(|(nonce, _)| nonce == nonce_b64) {
            return false;
        }
        seen.push((nonce_b64.to_string(), now));
        true
    }
}

/// The server's three checks in one call: the timestamp sits inside the ±30 s
/// window around `now_unix_ms`, the nonce has not been used before, and the
/// signature covers the same [`signature_input`] the client signed.
pub fn verify_headers(
    public: &PublicKey,
    headers: &SignedHeaders,
    method: &str,
    path: &str,
    body: &[u8],
    now_unix_ms: u64,
    nonces: &NonceCache,
) -> Result<(), VerifyError> {
    if headers.ts_unix_ms.abs_diff(now_unix_ms) > TIME_WINDOW_MS {
        return Err(VerifyError::TimeWindow);
    }
    if !nonces.insert_and_check(&headers.id, &headers.nonce_b64) {
        return Err(VerifyError::NonceReplay);
    }
    let signature_bytes = STANDARD
        .decode(&headers.signature_b64)
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    let signature = Signature::try_from(&signature_bytes[..])
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    let input = signature_input(method, path, body, headers.ts_unix_ms, &headers.nonce_b64);
    public
        .verify(&input, &signature)
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    Ok(())
}
