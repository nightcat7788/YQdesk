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

use std::collections::{HashMap, VecDeque};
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

/// Account session token header (`X-YQ-Account`) sent on account API calls,
/// `/devices/challenge` (as an alternative to `X-YQ-Reg` for logged-in users),
/// and `/devices` for account-scoped device lists.
pub const ACCOUNT_TOKEN_HEADER: &str = "X-YQ-Account";

/// Widest timestamp difference, in milliseconds, [`verify_headers`] still
/// accepts: ±30 s around the server's now.
const TIME_WINDOW_MS: u64 = 30_000;

/// Maximum accepted length of `X-YQ-Nonce` (base64 of 16 bytes is 24 chars;
/// capping at 64 bounds per-entry memory inside [`NonceCache`]).
const MAX_NONCE_B64_LEN: usize = 64;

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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceRow {
    pub short_id: String,
    pub name: String,
    pub online: bool,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub wol_mac: String,
    #[serde(default)]
    pub wol_broadcast: String,
    #[serde(default)]
    pub last_seen_unix_ms: Option<u64>,
    #[serde(default)]
    pub account_bound: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicesReply {
    pub devices: Vec<DeviceRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayReply {
    pub relay_url: Option<String>,
}

/// Request body for `POST /api/v1/account/register`.
/// Manual `Debug` redacts `password`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountRegisterRequest {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for AccountRegisterRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountRegisterRequest")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Request body for `POST /api/v1/account/login`.
/// Manual `Debug` redacts `password`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountLoginRequest {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for AccountLoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLoginRequest")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Reply for `POST /api/v1/account/register` and `POST /api/v1/account/login`.
/// Manual `Debug` redacts `session_token`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountAuthReply {
    pub username: String,
    pub session_token: String,
    pub expires_unix_ms: u64,
}

impl std::fmt::Debug for AccountAuthReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountAuthReply")
            .field("username", &self.username)
            .field("session_token", &"<redacted>")
            .field("expires_unix_ms", &self.expires_unix_ms)
            .finish()
    }
}

/// Optional body for `POST /api/v1/account/devices/bind`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountBindDeviceRequest {
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub wol_mac: Option<String>,
    #[serde(default)]
    pub wol_broadcast: Option<String>,
}

/// Request body for `POST /api/v1/account/devices/{short_id}/meta`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountDeviceMetaRequest {
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub wol_mac: Option<String>,
    #[serde(default)]
    pub wol_broadcast: Option<String>,
}

/// Request body for `POST /api/v1/share` (time-limited read-only screen share).
/// Manual `Debug` redacts `temp_code` so live credentials never enter logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct CreateShareRequest {
    pub ttl_secs: u32,
    pub temp_code: String,
    #[serde(default)]
    pub device_name: String,
}

impl std::fmt::Debug for CreateShareRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateShareRequest")
            .field("ttl_secs", &self.ttl_secs)
            .field("temp_code", &"<redacted>")
            .field("device_name", &self.device_name)
            .finish()
    }
}

/// Reply for `POST /api/v1/share`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateShareReply {
    pub share_id: String,
    pub share_token: String,
    pub share_path: String,
    pub expires_unix_ms: u64,
}

/// Request body for `POST /api/v1/share/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeShareRequest {
    pub share_id: String,
}

/// Request body for `POST /api/v1/gnb/account`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbAccountRequest {
    #[serde(alias = "public_key", alias = "device_public_key", alias = "publicKey")]
    pub device_public_key: String,
    #[serde(default, alias = "short_id")]
    pub short_id: String,
    #[serde(default, alias = "device_name", alias = "name")]
    pub device_name: String,
}

/// Request body for `POST /api/v1/gnb/room`.
/// Carries only `room_proof = SHA256("yq-gnb-room:" + room_id + ":" + passcode)`
/// — plaintext room passcodes never leave the client.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbRoomRequest {
    #[serde(alias = "room_id")]
    pub room_id: String,
    #[serde(alias = "room_proof")]
    pub room_proof: String,
    #[serde(alias = "public_key", alias = "device_public_key", alias = "publicKey")]
    pub device_public_key: String,
    #[serde(default, alias = "short_id")]
    pub short_id: String,
    #[serde(default, alias = "device_name", alias = "name")]
    pub device_name: String,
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

/// Nonces remembered for one signer id at most: above this, the signer's
/// oldest live entry is dropped.
pub const NONCE_CAP_PER_SIGNER: usize = 32;
/// Nonces remembered over all signers at most: above this, the oldest live
/// entry overall is dropped.
pub const NONCE_CAP_TOTAL: usize = 65_536;

/// One-time nonces per signer id, with a time-to-live and size caps: the TTL
/// bounds how long an entry lives, [`NONCE_CAP_PER_SIGNER`] and
/// [`NONCE_CAP_TOTAL`] bound how many are kept. The server owns one; every
/// accepted request records its nonce here and a replayed one is rejected
/// while its entry lives.
///
/// The caps trade completeness for memory: when a cap is reached the oldest
/// live entry is dropped, so under pressure a recorded nonce can come back
/// and be replayed within its remaining TTL. Only a *verified* signature
/// records a nonce (ruling R-2A-15: `verify_headers` verifies before it
/// records), so junk traffic never grows the cache and never evicts
/// anything — the caps bound the request volume of genuine key holders. A
/// caller that can should still refuse an unknown signer before consulting
/// the cache (the server does), so an unregistered key's valid signatures
/// write no entries either.
#[derive(Debug)]
pub struct NonceCache {
    ttl: Duration,
    per_signer: usize,
    total: usize,
    entries: Mutex<CacheEntries>,
}

/// The cache's mutable state. Two views over the same live entries:
/// `per_signer` answers "has this signer used this nonce?" and keeps each
/// signer's entries in arrival order; `order` keeps every entry in arrival
/// order across signers so the total cap can drop the oldest. Entries
/// evicted by the per-signer cap are only dropped from `order` lazily, when
/// they reach its front — so `order` may briefly hold already-evicted
/// entries and `live` counts only what `per_signer` holds.
#[derive(Debug, Default)]
struct CacheEntries {
    per_signer: HashMap<String, VecDeque<(String, Instant)>>,
    order: VecDeque<(String, String, Instant)>,
    live: usize,
}

impl NonceCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            per_signer: NONCE_CAP_PER_SIGNER,
            total: NONCE_CAP_TOTAL,
            entries: Mutex::new(CacheEntries::default()),
        }
    }

    /// The caps are fixed constants for production; tests build tiny tables
    /// through this constructor.
    #[cfg(test)]
    fn with_caps(ttl: Duration, per_signer: usize, total: usize) -> Self {
        Self {
            ttl,
            per_signer,
            total,
            entries: Mutex::new(CacheEntries::default()),
        }
    }

    /// Records `nonce_b64` for `id` and reports whether it is fresh
    /// (`true` = first use, `false` = already seen inside the TTL). Expired
    /// entries are pruned on the way in; the caps drop the oldest live
    /// entries when reached.
    pub fn insert_and_check(&self, id: &str, nonce_b64: &str) -> bool {
        let now = Instant::now();
        let mut cache = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Split the guard's fields apart: borrows through a mutex guard do
        // not nest, but disjoint fields do.
        let CacheEntries {
            per_signer,
            order,
            live,
        } = &mut *cache;

        // Drop arrival-order front entries that are expired, or already
        // evicted from their signer (lazy deletion, see `CacheEntries`).
        // This keeps the front the genuine oldest entry, so the caps below
        // drop the oldest, and drains expired entries no signer revisits.
        while let Some((entry_id, entry_nonce, stamped)) = order.front().cloned() {
            if now.duration_since(stamped) < self.ttl
                && signer_holds_at(per_signer, &entry_id, &entry_nonce, stamped)
            {
                break;
            }
            order.pop_front();
            if now.duration_since(stamped) >= self.ttl
                && remove_signer_nonce_at(per_signer, &entry_id, &entry_nonce, stamped)
            {
                *live -= 1;
            }
        }

        // The signer's own prune and membership check.
        let seen = per_signer.entry(id.to_string()).or_default();
        let held = seen.len();
        seen.retain(|(_, stamped)| now.duration_since(*stamped) < self.ttl);
        *live -= held - seen.len();
        if seen.iter().any(|(nonce, _)| nonce == nonce_b64) {
            return false;
        }
        seen.push_back((nonce_b64.to_string(), now));
        order.push_back((id.to_string(), nonce_b64.to_string(), now));
        *live += 1;

        // The per-signer cap: drop this signer's oldest live entries. Their
        // copies in `order` go lazily when they reach the front.
        while seen.len() > self.per_signer {
            seen.pop_front();
            *live -= 1;
        }

        // Compact `order` if stale lazy-deleted entries accumulate behind a
        // pinned live front, bounding memory to O(total).
        let order_cap = self.total.saturating_mul(2).max(16);
        if order.len() > order_cap {
            order.retain(|(entry_id, entry_nonce, stamped)| {
                now.duration_since(*stamped) < self.ttl
                    && signer_holds_at(per_signer, entry_id, entry_nonce, *stamped)
            });
        }

        // The total cap: drop arrival-order fronts — stale ones first, they
        // cost nothing — until the oldest live entry has gone with them.
        if *live > self.total {
            let mut dropped_live = false;
            while !dropped_live {
                let Some((entry_id, entry_nonce, stamped)) = order.pop_front() else {
                    break;
                };
                if remove_signer_nonce_at(per_signer, &entry_id, &entry_nonce, stamped) {
                    *live -= 1;
                    dropped_live = true;
                }
            }
        }
        true
    }
}

/// Whether the signer still holds this exact `(nonce, stamped)` entry.
fn signer_holds_at(
    per_signer: &HashMap<String, VecDeque<(String, Instant)>>,
    id: &str,
    nonce: &str,
    stamped: Instant,
) -> bool {
    per_signer.get(id).is_some_and(|seen| {
        seen.iter()
            .any(|(held, held_at)| held == nonce && *held_at == stamped)
    })
}

/// Removes the exact `(nonce, stamped)` entry from its signer so a stale
/// lazy-deleted arrival record can never evict a re-inserted live nonce.
fn remove_signer_nonce_at(
    per_signer: &mut HashMap<String, VecDeque<(String, Instant)>>,
    id: &str,
    nonce: &str,
    stamped: Instant,
) -> bool {
    let Some(seen) = per_signer.get_mut(id) else {
        return false;
    };
    let Some(position) = seen
        .iter()
        .position(|(held, held_at)| held == nonce && *held_at == stamped)
    else {
        return false;
    };
    seen.remove(position);
    if seen.is_empty() {
        per_signer.remove(id);
    }
    true
}

/// The server's three checks in one call, in this order (ruling R-2A-15):
/// the timestamp sits inside the ±30 s window around `now_unix_ms`, the
/// signature covers the same [`signature_input`] the client signed, and
/// only a *verified* signature's nonce is recorded — a replayed one is
/// rejected. A bad signature therefore costs one verification and no cache
/// entry: junk under any id cannot evict a device's live nonces.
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
    if headers.nonce_b64.len() > MAX_NONCE_B64_LEN {
        return Err(VerifyError::Signature("nonce too long".into()));
    }
    let signature_bytes = STANDARD
        .decode(&headers.signature_b64)
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    let signature = Signature::try_from(&signature_bytes[..])
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    let canonical_id = public.to_string();
    if headers.id != canonical_id {
        return Err(VerifyError::Signature("non-canonical id".into()));
    }
    let input = signature_input(method, path, body, headers.ts_unix_ms, &headers.nonce_b64);
    public
        .verify(&input, &signature)
        .map_err(|e| VerifyError::Signature(e.to_string()))?;
    if !nonces.insert_and_check(&canonical_id, &headers.nonce_b64) {
        return Err(VerifyError::NonceReplay);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A replayed nonce is rejected while it lives; a second nonce from the
    /// same signer is fine.
    #[test]
    fn a_nonce_replays_are_rejected_inside_the_ttl() {
        let cache = NonceCache::new(Duration::from_secs(60));
        assert!(cache.insert_and_check("key", "n1"));
        assert!(
            !cache.insert_and_check("key", "n1"),
            "the same nonce twice is a replay"
        );
        assert!(cache.insert_and_check("key", "n2"));
    }

    /// The TTL prune: an entry that has expired leaves the cache, so its
    /// nonce is fresh again.
    #[test]
    fn an_expired_nonce_is_pruned_on_insert() {
        let cache = NonceCache::with_caps(
            Duration::from_millis(20),
            NONCE_CAP_PER_SIGNER,
            NONCE_CAP_TOTAL,
        );
        assert!(cache.insert_and_check("key", "n1"));
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            cache.insert_and_check("key", "n1"),
            "the expired entry was pruned, the nonce is fresh again"
        );
    }

    /// The per-signer cap drops the signer's oldest live entry: the dropped
    /// nonce is acceptable again (the documented trade-off), the two still
    /// held stay rejected.
    #[test]
    fn the_per_signer_cap_drops_the_oldest_live_nonce() {
        let cache = NonceCache::with_caps(Duration::from_secs(60), 2, 100);
        assert!(cache.insert_and_check("key", "n1"));
        assert!(cache.insert_and_check("key", "n2"));
        assert!(
            cache.insert_and_check("key", "n3"),
            "the third entry evicts the first"
        );
        assert!(!cache.insert_and_check("key", "n2"));
        assert!(!cache.insert_and_check("key", "n3"));
        assert!(
            cache.insert_and_check("key", "n1"),
            "n1 was evicted and is acceptable again"
        );
    }

    /// The total cap drops the oldest live entry across signers: signer "a"
    /// holds one nonce, three signers fill the table, the fourth signer's
    /// entry evicts the oldest ("a1") — not one of the newer ones.
    #[test]
    fn the_total_cap_drops_the_oldest_live_entry_across_signers() {
        let cache = NonceCache::with_caps(Duration::from_secs(60), 8, 3);
        assert!(cache.insert_and_check("a", "a1"));
        assert!(cache.insert_and_check("b", "b1"));
        assert!(cache.insert_and_check("c", "c1"));
        assert!(
            cache.insert_and_check("d", "d1"),
            "the table evicts a1 to make room"
        );
        assert!(!cache.insert_and_check("b", "b1"));
        assert!(!cache.insert_and_check("c", "c1"));
        assert!(!cache.insert_and_check("d", "d1"));
        assert!(
            cache.insert_and_check("a", "a1"),
            "a1 was evicted and is acceptable again"
        );
    }

    /// Entries evicted by the per-signer cap sit stale in the arrival order
    /// until they reach its front; the total cap must skip them and drop
    /// the oldest live entry instead.
    #[test]
    fn per_signer_evictions_do_not_confuse_the_total_cap() {
        let cache = NonceCache::with_caps(Duration::from_secs(60), 1, 2);
        assert!(cache.insert_and_check("a", "a1"));
        assert!(
            cache.insert_and_check("a", "a2"),
            "a1 is evicted by the signer cap"
        );
        assert!(cache.insert_and_check("b", "b1"));
        assert!(
            cache.insert_and_check("c", "c1"),
            "the stale a1 is skipped; the oldest live entry (a2) is dropped"
        );
        assert!(
            !cache.insert_and_check("b", "b1"),
            "b1 survives the eviction"
        );
        assert!(
            cache.insert_and_check("a", "a2"),
            "a2 was evicted and is acceptable again"
        );
    }

    /// The headers of a valid request with one signature byte flipped.
    fn tampered(mut headers: SignedHeaders) -> SignedHeaders {
        let mut signature = STANDARD
            .decode(&headers.signature_b64)
            .expect("signature b64");
        let last = signature.len() - 1;
        signature[last] ^= 0x01;
        headers.signature_b64 = STANDARD.encode(&signature);
        headers
    }

    /// Ruling R-2A-15: a bad signature never records its nonce. Ten junk
    /// requests with fresh nonces, then the same junk request over and over,
    /// are all signature errors — never a replay error — and the cache
    /// stays empty.
    #[test]
    fn wrong_signatures_leave_the_nonce_cache_untouched() {
        let secret = SecretKey::generate();
        let public = secret.public();
        let path = "/api/v1/devices";
        let nonces = NonceCache::with_caps(Duration::from_secs(60), 2, 3);
        let mut same_junk = None;
        for i in 0..10u64 {
            let junk = tampered(sign_headers(
                &secret,
                "GET",
                path,
                b"",
                1_000,
                &[(i as u8 + 1); 16],
            ));
            let error = verify_headers(&public, &junk, "GET", path, b"", 1_000, &nonces)
                .expect_err("a tampered signature must fail");
            assert!(
                matches!(error, VerifyError::Signature(_)),
                "junk attempt {i} must be a signature error, got {error:?}"
            );
            if i == 0 {
                same_junk = Some(junk);
            }
        }
        // The very same junk request replayed: still a signature error —
        // its nonce was never recorded, so it can never read as a replay.
        let junk = same_junk.expect("the first junk request");
        for _ in 0..5 {
            let error = verify_headers(&public, &junk, "GET", path, b"", 1_000, &nonces)
                .expect_err("a tampered signature must fail");
            assert!(
                matches!(error, VerifyError::Signature(_)),
                "the same junk request must stay a signature error, got {error:?}"
            );
        }
    }

    /// Ruling R-2A-15: a valid request goes through and its byte-identical
    /// replay dies on the nonce check.
    #[test]
    fn a_valid_request_then_its_replay_is_nonce_replay() {
        let secret = SecretKey::generate();
        let public = secret.public();
        let path = "/api/v1/devices";
        let nonces = NonceCache::new(Duration::from_secs(60));
        let valid = sign_headers(&secret, "GET", path, b"", 1_000, &[9u8; 16]);
        verify_headers(&public, &valid, "GET", path, b"", 1_000, &nonces)
            .expect("the first valid request goes through");
        let error = verify_headers(&public, &valid, "GET", path, b"", 1_000, &nonces)
            .expect_err("the replay must fail");
        assert!(
            matches!(error, VerifyError::NonceReplay),
            "the replay must be a nonce error, got {error:?}"
        );
    }

    /// The replay hole R-2A-15 closes: a flood of wrong signatures under a
    /// registered device's id must not evict that device's earlier valid
    /// nonce — after the flood, the valid request's replay is still caught
    /// as a replay. (With a per-signer cap of 2, two recorded junk entries
    /// would have evicted it; the signature-first order records none.)
    #[test]
    fn a_junk_flood_cannot_evict_a_devices_live_nonce() {
        let secret = SecretKey::generate();
        let public = secret.public();
        let path = "/api/v1/devices";
        let nonces = NonceCache::with_caps(Duration::from_secs(60), 2, 3);
        let valid = sign_headers(&secret, "GET", path, b"", 1_000, &[5u8; 16]);
        verify_headers(&public, &valid, "GET", path, b"", 1_000, &nonces)
            .expect("the device's request goes through");
        for i in 0..20u64 {
            let junk = tampered(sign_headers(
                &secret,
                "GET",
                path,
                b"",
                1_000,
                &[(i as u8 + 100); 16],
            ));
            let error = verify_headers(&public, &junk, "GET", path, b"", 1_000, &nonces)
                .expect_err("a tampered signature must fail");
            assert!(
                matches!(error, VerifyError::Signature(_)),
                "flood attempt {i} must be a signature error, got {error:?}"
            );
        }
        let error = verify_headers(&public, &valid, "GET", path, b"", 1_000, &nonces)
            .expect_err("the replayed valid request must fail");
        assert!(
            matches!(error, VerifyError::NonceReplay),
            "the flood must not have evicted the live nonce, got {error:?}"
        );
    }

    #[test]
    fn non_canonical_id_encoding_cannot_bypass_replay_check() {
        let secret = SecretKey::generate();
        let public = secret.public();
        let path = "/api/v1/devices";
        let nonces = NonceCache::new(Duration::from_secs(60));
        let valid = sign_headers(&secret, "GET", path, b"", 1_000, &[7u8; 16]);
        verify_headers(&public, &valid, "GET", path, b"", 1_000, &nonces)
            .expect("first canonical request passes");
        let mut alt = valid.clone();
        alt.id = valid.id.to_ascii_uppercase();
        assert_ne!(alt.id, valid.id);
        let err = verify_headers(&public, &alt, "GET", path, b"", 1_000, &nonces)
            .expect_err("non-canonical id encoding must be rejected");
        assert!(matches!(err, VerifyError::Signature(_)));
    }

    #[test]
    fn order_queue_is_compacted_behind_a_pinned_front() {
        let cache = NonceCache::with_caps(Duration::from_secs(60), 2, 10);
        assert!(cache.insert_and_check("pinned", "p0"));
        for i in 0..200u32 {
            assert!(cache.insert_and_check("churn", &format!("n{i}")));
        }
        let guard = cache.entries.lock().unwrap();
        assert!(
            guard.order.len() <= 20,
            "order queue must stay bounded, got {}",
            guard.order.len()
        );
    }

    #[test]
    fn oversize_nonce_is_rejected_before_recording() {
        let secret = SecretKey::generate();
        let public = secret.public();
        let path = "/api/v1/devices";
        let nonces = NonceCache::new(Duration::from_secs(60));
        let long_nonce = "A".repeat(65);
        let sig = secret.sign(&signature_input("GET", path, b"", 1_000, &long_nonce));
        let headers = SignedHeaders {
            id: public.to_string(),
            ts_unix_ms: 1_000,
            nonce_b64: long_nonce,
            signature_b64: STANDARD.encode(sig.to_bytes()),
        };
        let err = verify_headers(&public, &headers, "GET", path, b"", 1_000, &nonces)
            .expect_err("nonce longer than 64 bytes must be rejected");
        assert!(matches!(err, VerifyError::Signature(_)));
    }
}
