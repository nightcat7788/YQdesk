//! Request authentication: the four signed headers on every authenticated
//! route, the per-source wrong-code limit on the challenge route, and the
//! registration code's Argon2id hashing.
//!
//! Everything here that can reject a request answers with the same constant
//! 401 (`api::unauthorized`) — a wrong registration code, an unknown key, a
//! stale timestamp and a replayed nonce are indistinguishable on the wire
//! (Review Focus 7).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use argon2::{Algorithm, Argon2, Params, PasswordHasher, PasswordVerifier, Version};
use axum::extract::Request;
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::PublicKey;
use sha2::{Digest, Sha256};
use yq_core::directory::{
    ACCOUNT_TOKEN_HEADER, REGISTRATION_CODE_HEADER, SignedHeaders, verify_headers,
};

use crate::api::{
    ApiState, WRONG_CODE_MAX_FAILURES, WRONG_CODE_WINDOW, internal, read_body, unauthorized,
    unix_ms,
};
use crate::db::{AccountRecord, DeviceRecord};

/// The 31-character table without easily confused characters (the same one
/// the app's temporary codes use).
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A generated registration code is 16 characters long.
const CODE_LEN: usize = 16;

/// Maximum accepted length of the `X-YQ-Reg` header before rejecting without
/// running Argon2id.
pub const MAX_REGISTRATION_CODE_LEN: usize = 256;

/// Maximum accepted length of the `X-YQ-Account` header.
pub const MAX_ACCOUNT_TOKEN_LEN: usize = 128;

/// Account session lifetime: 90 days.
pub const ACCOUNT_SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(90 * 24 * 3600);

/// Maximum concurrent Argon2id verifications across the server.
pub const MAX_CONCURRENT_ARGON2: usize = 8;

/// Hard ceiling on tracked rate-limit buckets so spoofed or distributed IPv4 /
/// IPv6 `/64` floods can never exhaust server memory.
pub const MAX_RATE_LIMIT_ENTRIES: usize = 8_192;

/// Normalized rate-limiting key:
/// - IPv4 addresses (and IPv4-mapped IPv6 `::ffff:a.b.c.d`) map to `/32`
/// - Native IPv6 addresses map to their high 64-bit `/64` subnet prefix
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateLimitKey {
    V4(std::net::Ipv4Addr),
    V6Prefix64(u64),
}

impl RateLimitKey {
    pub fn from_ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    Self::V4(mapped)
                } else {
                    let o = v6.octets();
                    let prefix =
                        u64::from_be_bytes([o[0], o[1], o[2], o[3], o[4], o[5], o[6], o[7]]);
                    Self::V6Prefix64(prefix)
                }
            }
        }
    }
}

/// Generates a 32-byte random session token encoded as URL-safe base64 and
/// returns `(plaintext_token, sha256_hash)`. Only `sha256_hash` is persisted.
pub fn generate_session_token() -> Result<(String, [u8; 32]), getrandom::Error> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw)?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    let hash = hash_session_token(&token);
    Ok((token, hash))
}

/// SHA-256 hash of a session token string.
pub fn hash_session_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Validates a username: 3..=64 ASCII alphanumeric or `_`, `.`, `-`, `@`.
pub fn validate_username(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if !(3..=64).contains(&trimmed.len()) {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'@'))
    {
        return None;
    }
    Some(trimmed)
}

/// Validates an account password: 8..=128 Unicode scalar characters.
pub fn validate_password(raw: &str) -> bool {
    let len = raw.chars().count();
    (8..=128).contains(&len)
}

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

/// Generates a 16-character registration code from the unconfusable table
/// using rejection sampling so every symbol is uniformly likely.
pub fn generate_registration_code() -> Result<String, getrandom::Error> {
    let limit = (256 / CODE_ALPHABET.len()) * CODE_ALPHABET.len();
    let mut out = String::with_capacity(CODE_LEN);
    let mut buf = [0u8; 32];
    while out.len() < CODE_LEN {
        getrandom::getrandom(&mut buf)?;
        for &b in &buf {
            if usize::from(b) < limit {
                out.push(CODE_ALPHABET[usize::from(b) % CODE_ALPHABET.len()] as char);
                if out.len() == CODE_LEN {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Parses one forwarded IP token: plain `IpAddr`, `SocketAddr`
/// (`ip:port` / `[ipv6]:port`), or bracketed `[ipv6]`.
fn parse_forwarded_ip(raw: &str) -> Option<IpAddr> {
    let s = raw.trim();
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = s.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']'))
        && let Ok(ip) = inner.parse::<Ipv6Addr>()
    {
        return Some(IpAddr::V6(ip));
    }
    None
}

/// Resolves the rate-limiting client IP. Direct deployments ignore proxy
/// headers; behind a trusted reverse proxy (`trust_proxy = true`), ONLY the
/// rightmost comma-separated token of the LAST `X-Forwarded-For` header is
/// inspected (never walking leftward into client-prepended values); when no
/// `X-Forwarded-For` header is present, the last `X-Real-IP` header is
/// checked with the same parser. Any unparseable or non-ASCII value falls
/// back to the TCP peer address.
pub(crate) fn client_ip(parts: &Parts, peer: IpAddr, trust_proxy: bool) -> IpAddr {
    if !trust_proxy {
        return peer;
    }
    if let Some(xff_val) = parts.headers.get_all("x-forwarded-for").iter().next_back() {
        return xff_val
            .to_str()
            .ok()
            .and_then(|xff| xff.rsplit(',').next())
            .and_then(parse_forwarded_ip)
            .unwrap_or(peer);
    }
    if let Some(real_val) = parts.headers.get_all("x-real-ip").iter().next_back() {
        return real_val
            .to_str()
            .ok()
            .and_then(parse_forwarded_ip)
            .unwrap_or(peer);
    }
    peer
}

#[derive(Clone, Copy, Debug)]
struct SourceWindow {
    failures: u32,
    in_flight: u32,
    start: Instant,
}

/// RAII reservation for one in-flight registration-code check from a normalized
/// source key. Dropping it without calling [`Self::succeed`] or [`Self::fail`]
/// releases the in-flight slot without recording a failure.
pub struct WrongCodeAttempt {
    limiter: Arc<WrongCodeLimiter>,
    source: RateLimitKey,
    now: Instant,
    completed: bool,
}

impl WrongCodeAttempt {
    /// Releases the in-flight slot after a valid code without counting a failure.
    pub fn succeed(mut self) {
        self.completed = true;
        self.limiter.finish_success(self.source);
    }

    /// Releases the in-flight slot and records one wrong-code failure.
    pub fn fail(mut self) {
        self.completed = true;
        self.limiter.finish_failure(self.source, self.now);
    }
}

impl Drop for WrongCodeAttempt {
    fn drop(&mut self) {
        if !self.completed {
            self.limiter.finish_success(self.source);
        }
    }
}

/// Wrong registration codes / credentials per normalized source (IPv4 `/32`,
/// IPv6 `/64`), counted in memory with a hard `<= 8,192` table cap: after
/// [`WRONG_CODE_MAX_FAILURES`] failures (including in-flight attempts) inside
/// [`WRONG_CODE_WINDOW`] the source is locked for the rest of that window (and
/// the Argon2id check is skipped, so locking costs nothing).
pub struct WrongCodeLimiter {
    max_entries: usize,
    entries: Mutex<HashMap<RateLimitKey, SourceWindow>>,
}

impl WrongCodeLimiter {
    pub fn new() -> Self {
        Self::with_max_entries(MAX_RATE_LIMIT_ENTRIES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn prune_expired(entries: &mut HashMap<RateLimitKey, SourceWindow>, now: Instant) {
        entries.retain(|_, w| {
            if now.duration_since(w.start) < WRONG_CODE_WINDOW {
                true
            } else if w.in_flight > 0 {
                w.failures = 0;
                w.start = now;
                true
            } else {
                false
            }
        });
    }

    fn ensure_capacity_for(
        entries: &mut HashMap<RateLimitKey, SourceWindow>,
        incoming: RateLimitKey,
        max_entries: usize,
    ) {
        if entries.contains_key(&incoming) {
            return;
        }
        while entries.len() >= max_entries {
            let victim = entries
                .iter()
                .filter(|(_, w)| w.in_flight == 0 && w.failures < WRONG_CODE_MAX_FAILURES)
                .min_by_key(|(_, w)| w.start)
                .or_else(|| {
                    entries
                        .iter()
                        .filter(|(_, w)| w.in_flight == 0)
                        .min_by_key(|(_, w)| w.start)
                })
                .or_else(|| entries.iter().min_by_key(|(_, w)| w.start))
                .map(|(&k, _)| k);
            let Some(victim) = victim else {
                break;
            };
            entries.remove(&victim);
        }
    }

    /// `true` while the source may present a code. Expired windows are
    /// pruned on the way in, so the table stays bounded.
    pub fn allows(&self, source: IpAddr, now: Instant) -> bool {
        let key = RateLimitKey::from_ip(source);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut entries, now);
        match entries.get(&key) {
            Some(w) => w.failures.saturating_add(w.in_flight) < WRONG_CODE_MAX_FAILURES,
            None => true,
        }
    }

    /// Reserves one in-flight verification slot for `source` if
    /// `failures + in_flight < WRONG_CODE_MAX_FAILURES`. Prevents a concurrent
    /// burst of requests from one IP / IPv6 `/64` from all passing the gate
    /// before any Argon2id check finishes.
    pub fn try_begin(self: &Arc<Self>, source: IpAddr, now: Instant) -> Option<WrongCodeAttempt> {
        let key = RateLimitKey::from_ip(source);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut entries, now);
        Self::ensure_capacity_for(&mut entries, key, self.max_entries);
        let entry = entries.entry(key).or_insert(SourceWindow {
            failures: 0,
            in_flight: 0,
            start: now,
        });
        if entry.failures.saturating_add(entry.in_flight) >= WRONG_CODE_MAX_FAILURES {
            return None;
        }
        entry.in_flight += 1;
        Some(WrongCodeAttempt {
            limiter: Arc::clone(self),
            source: key,
            now,
            completed: false,
        })
    }

    /// Records one wrong code for the source; a failure after the window has
    /// passed starts a fresh window.
    pub fn record_failure(&self, source: IpAddr, now: Instant) {
        let key = RateLimitKey::from_ip(source);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut entries, now);
        Self::ensure_capacity_for(&mut entries, key, self.max_entries);
        let entry = entries.entry(key).or_insert(SourceWindow {
            failures: 0,
            in_flight: 0,
            start: now,
        });
        entry.failures = entry.failures.saturating_add(1);
    }

    fn finish_success(&self, key: RateLimitKey) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(w) = entries.get_mut(&key) {
            w.in_flight = w.in_flight.saturating_sub(1);
            if w.failures == 0 && w.in_flight == 0 {
                entries.remove(&key);
            }
        }
    }

    fn finish_failure(&self, key: RateLimitKey, now: Instant) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::prune_expired(&mut entries, now);
        Self::ensure_capacity_for(&mut entries, key, self.max_entries);
        let entry = entries.entry(key).or_insert(SourceWindow {
            failures: 0,
            in_flight: 0,
            start: now,
        });
        entry.in_flight = entry.in_flight.saturating_sub(1);
        entry.failures = entry.failures.saturating_add(1);
    }
}

/// Bounded fixed-window request rate limiter keyed by [`RateLimitKey`]
/// (IPv4 `/32`, IPv6 `/64`) with a hard entry cap (`<= 8,192`) to prevent
/// enumeration brute-forcing and memory exhaustion.
struct SourceLimiterState {
    entries: HashMap<RateLimitKey, (u32, Instant)>,
    last_prune: Option<Instant>,
}

pub struct SourceRateLimiter {
    max_requests: u32,
    window: std::time::Duration,
    max_entries: usize,
    state: Mutex<SourceLimiterState>,
}

impl SourceRateLimiter {
    pub fn new(max_requests: u32, window: std::time::Duration) -> Self {
        Self::with_max_entries(max_requests, window, MAX_RATE_LIMIT_ENTRIES)
    }

    pub fn with_max_entries(
        max_requests: u32,
        window: std::time::Duration,
        max_entries: usize,
    ) -> Self {
        Self {
            max_requests,
            window,
            max_entries: max_entries.max(1),
            state: Mutex::new(SourceLimiterState {
                entries: HashMap::new(),
                last_prune: None,
            }),
        }
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Records one hit from `source` and returns `true` if within budget.
    pub fn check_and_record(&self, source: IpAddr, now: Instant) -> bool {
        let key = RateLimitKey::from_ip(source);
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let SourceLimiterState {
            entries,
            last_prune,
        } = &mut *guard;
        let should_prune = entries.len() >= self.max_entries
            || last_prune.is_some_and(|prev| now.saturating_duration_since(prev) >= self.window);
        if should_prune {
            entries.retain(|_, (_, start)| now.saturating_duration_since(*start) < self.window);
            *last_prune = Some(now);
        } else if last_prune.is_none() {
            *last_prune = Some(now);
        }
        if let Some((count, start)) = entries.get_mut(&key) {
            if now.saturating_duration_since(*start) >= self.window {
                *count = 1;
                *start = now;
                return true;
            }
            if *count >= self.max_requests {
                return false;
            }
            *count += 1;
            return true;
        }
        while entries.len() >= self.max_entries {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (_, start))| *start)
                .map(|(&k, _)| k)
            else {
                break;
            };
            entries.remove(&oldest);
        }
        entries.insert(key, (1, now));
        true
    }
}

impl Default for WrongCodeLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Verifies `X-YQ-Reg` against the cached Argon2id hash under `WrongCodeLimiter`
/// and `argon2_permits`. Shared by `RegistrationGuard` and `account_register`
/// (which validates non-empty credentials before touching `WrongCodeLimiter`).
pub(crate) async fn verify_registration_guard(
    parts: &Parts,
    peer: IpAddr,
    state: &ApiState,
) -> Result<(), Response> {
    let source = client_ip(parts, peer, state.trust_proxy);
    let now = Instant::now();
    let Some(attempt) = state.wrong_codes.try_begin(source, now) else {
        return Err(unauthorized());
    };
    let code = parts
        .headers
        .get(REGISTRATION_CODE_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|code| !code.is_empty() && code.len() <= MAX_REGISTRATION_CODE_LEN)
        .map(str::to_owned);
    let Some(code) = code else {
        attempt.fail();
        return Err(unauthorized());
    };
    let Ok(permit) = Arc::clone(&state.argon2_permits).acquire_owned().await else {
        return Err(internal());
    };
    let hash = Arc::clone(&state.registration_hash);
    let checked = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let ok = verify_registration_code(&hash, &code);
        if ok {
            attempt.succeed();
        } else {
            attempt.fail();
        }
        ok
    })
    .await
    .unwrap_or(false);
    if !checked {
        return Err(unauthorized());
    }
    Ok(())
}

/// Extracts an account session token from `X-YQ-Account` or
/// `Authorization: Bearer <token>`.
pub(crate) fn extract_account_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(tok) = headers
        .get(ACCOUNT_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.len() <= MAX_ACCOUNT_TOKEN_LEN)
    {
        return Some(tok);
    }
    if let Some(raw_auth) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = raw_auth.trim();
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let tok = trimmed[7..].trim();
            if !tok.is_empty() && tok.len() <= MAX_ACCOUNT_TOKEN_LEN {
                return Some(tok);
            }
        }
    }
    None
}

/// The challenge route's guard: refuses a source that is locked for wrong
/// codes, then checks the `X-YQ-Reg` header against the cached Argon2id hash
/// under the server's concurrency bound. A missing, oversized, wrong or
/// over-limit credential is the same constant 401.
pub struct RegistrationGuard;

impl FromRequestParts<ApiState> for RegistrationGuard {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Response> {
        let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
            // Only possible when the service was built without connect info;
            // `run_api` always builds it with.
            return Err(internal());
        };
        verify_registration_guard(parts, peer.ip(), state).await?;
        Ok(Self)
    }
}

/// Challenge route guard: accepts either a valid live `X-YQ-Account` /
/// `Authorization: Bearer` session token (so new devices can register using
/// only server URL + account login) or a valid `X-YQ-Reg` registration code
/// (rate-limited via `RegistrationGuard`).
pub struct ChallengeGuard;

impl FromRequestParts<ApiState> for ChallengeGuard {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Response> {
        if let Some(token) = extract_account_token(&parts.headers) {
            let hash = hash_session_token(token);
            let db = Arc::clone(&state.db);
            let now = unix_ms();
            match tokio::task::spawn_blocking(move || db.account_by_session_token_hash(&hash, now))
                .await
            {
                Ok(Ok(Some(_))) => return Ok(Self),
                Ok(Ok(None)) => {}
                Ok(Err(_)) | Err(_) => return Err(internal()),
            }
        }
        RegistrationGuard::from_request_parts(parts, state).await?;
        Ok(Self)
    }
}

/// Authenticated account session extracted from `X-YQ-Account` or
/// `Authorization: Bearer <token>`.
pub struct AccountAuth {
    pub account: AccountRecord,
    pub token_hash: [u8; 32],
}

impl FromRequestParts<ApiState> for AccountAuth {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Response> {
        let Some(token) = extract_account_token(&parts.headers) else {
            return Err(unauthorized());
        };
        let token_hash = hash_session_token(token);
        let db = Arc::clone(&state.db);
        let now = unix_ms();
        match tokio::task::spawn_blocking(move || {
            db.account_by_session_token_hash(&token_hash, now)
        })
        .await
        {
            Ok(Ok(Some(account))) => Ok(AccountAuth {
                account,
                token_hash,
            }),
            Ok(Ok(None)) => Err(unauthorized()),
            Ok(Err(_)) | Err(_) => Err(internal()),
        }
    }
}

/// Resolves an optional `X-YQ-Account` / `Authorization: Bearer` header. Returns:
/// - `Ok(None)` when neither header is present
/// - `Ok(Some(account))` when the header carries a valid live session token
/// - `Err(401)` when the header is present but invalid or expired
pub(crate) async fn resolve_optional_account(
    headers: &HeaderMap,
    state: &ApiState,
) -> Result<Option<AccountRecord>, Response> {
    let has_account_hdr = headers.contains_key(ACCOUNT_TOKEN_HEADER);
    let has_bearer_hdr = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            let t = raw.trim();
            t.len() >= 6 && t[..6].eq_ignore_ascii_case("bearer")
        });
    if !has_account_hdr && !has_bearer_hdr {
        return Ok(None);
    }
    let Some(token) = extract_account_token(headers) else {
        return Err(unauthorized());
    };
    let hash = hash_session_token(token);
    let db = Arc::clone(&state.db);
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || db.account_by_session_token_hash(&hash, now)).await {
        Ok(Ok(Some(account))) => Ok(Some(account)),
        Ok(Ok(None)) => Err(unauthorized()),
        Ok(Err(_)) | Err(_) => Err(internal()),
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
        let db = Arc::clone(&state.db);
        let key = *public.as_bytes();
        let device = match tokio::task::spawn_blocking(move || db.device_by_key(&key)).await {
            Ok(Ok(Some(device))) => device,
            Ok(Ok(None)) => return Err(unauthorized()),
            Ok(Err(_)) | Err(_) => return Err(internal()),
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
    fn client_ip_honors_proxy_headers_only_when_trusted() {
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let req = axum::http::Request::builder()
            .header("x-forwarded-for", "198.51.100.9, 203.0.113.42")
            .header("x-real-ip", "203.0.113.7")
            .body(())
            .expect("request");
        let (parts, ()) = req.into_parts();
        assert_eq!(client_ip(&parts, peer, false), peer);
        assert_eq!(
            client_ip(&parts, peer, true),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)),
            "rightmost X-Forwarded-For entry wins over client-prepended IP"
        );

        let req_real = axum::http::Request::builder()
            .header("x-real-ip", "203.0.113.7")
            .body(())
            .expect("request");
        let (parts_real, ()) = req_real.into_parts();
        assert_eq!(
            client_ip(&parts_real, peer, true),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))
        );
    }

    #[test]
    fn client_ip_reads_last_header_and_rightmost_token_without_walking_left() {
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);

        // Multi-header X-Forwarded-For spoofing: the client forged the first
        // header, the proxy appended the second; the LAST header must win.
        let multi = axum::http::Request::builder()
            .header("x-forwarded-for", "198.51.100.1")
            .header("x-forwarded-for", "203.0.113.55")
            .body(())
            .expect("request");
        let (parts_multi, ()) = multi.into_parts();
        assert_eq!(
            client_ip(&parts_multi, peer, true),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 55))
        );

        // Rightmost token with port (`ip:port` and `[ipv6]:port`) and bracketed
        // `[ipv6]` are parsed directly.
        for (raw, expected) in [
            (
                "198.51.100.9, 203.0.113.42:54321",
                IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)),
            ),
            (
                "198.51.100.9, [2001:db8::1]:8443",
                "2001:db8::1".parse::<IpAddr>().expect("ipv6"),
            ),
            (
                "198.51.100.9, [2001:db8::2]",
                "2001:db8::2".parse::<IpAddr>().expect("ipv6"),
            ),
            (
                "198.51.100.9, 2001:db8::3",
                "2001:db8::3".parse::<IpAddr>().expect("ipv6"),
            ),
        ] {
            let req = axum::http::Request::builder()
                .header("x-forwarded-for", raw)
                .body(())
                .expect("request");
            let (parts, ()) = req.into_parts();
            assert_eq!(client_ip(&parts, peer, true), expected, "raw={raw}");
        }

        // Unparseable rightmost token MUST fall back to peer and NEVER walk
        // leftward into a client-prepended IP (nor fall through to X-Real-IP).
        let unparseable = axum::http::Request::builder()
            .header("x-forwarded-for", "198.51.100.9, not-an-ip")
            .header("x-real-ip", "203.0.113.7")
            .body(())
            .expect("request");
        let (parts_bad, ()) = unparseable.into_parts();
        assert_eq!(client_ip(&parts_bad, peer, true), peer);

        // Non-ASCII last X-Forwarded-For falls back to peer.
        let mut req_non_ascii = axum::http::Request::builder()
            .header("x-forwarded-for", "198.51.100.9")
            .body(())
            .expect("request");
        req_non_ascii.headers_mut().append(
            "x-forwarded-for",
            axum::http::HeaderValue::from_bytes(&[0xff, 0xfe]).expect("header bytes"),
        );
        let (parts_non_ascii, ()) = req_non_ascii.into_parts();
        assert_eq!(client_ip(&parts_non_ascii, peer, true), peer);

        // Multi-header X-Real-IP uses the LAST header and accepts ip:port / [ipv6].
        let real_multi = axum::http::Request::builder()
            .header("x-real-ip", "198.51.100.1")
            .header("x-real-ip", "[2001:db8::9]:9000")
            .body(())
            .expect("request");
        let (parts_real_multi, ()) = real_multi.into_parts();
        assert_eq!(
            client_ip(&parts_real_multi, peer, true),
            "2001:db8::9".parse::<IpAddr>().expect("ipv6")
        );
    }

    #[test]
    fn concurrent_in_flight_attempts_cannot_bypass_wrong_code_limit() {
        let limiter = Arc::new(WrongCodeLimiter::new());
        let source = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let start = Instant::now();
        let mut attempts = Vec::new();
        for _ in 0..WRONG_CODE_MAX_FAILURES {
            attempts.push(
                limiter
                    .try_begin(source, start)
                    .expect("in-flight slot below limit"),
            );
        }
        // An 11th concurrent attempt is blocked immediately before any Argon2id
        // check has completed.
        assert!(limiter.try_begin(source, start).is_none());
        assert!(!limiter.allows(source, start));

        // Succeeding releases the in-flight reservation without adding a failure.
        attempts.pop().expect("attempt").succeed();
        assert!(limiter.allows(source, start));
        let extra = limiter
            .try_begin(source, start)
            .expect("slot freed after success");
        attempts.push(extra);
        assert!(limiter.try_begin(source, start).is_none());

        // Failing converts all in-flight reservations into recorded failures.
        for attempt in attempts {
            attempt.fail();
        }
        assert!(limiter.try_begin(source, start).is_none());
        assert!(!limiter.allows(source, start));
        assert!(limiter.allows(source, start + WRONG_CODE_WINDOW));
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

    #[test]
    fn ipv6_slash64_and_ipv4_mapped_addresses_share_normalized_rate_limit_buckets() {
        let limiter = WrongCodeLimiter::new();
        let now = Instant::now();

        let v6_a: IpAddr = "2001:db8:cafe:1234::1".parse().unwrap();
        let v6_b: IpAddr = "2001:db8:cafe:1234:aaaa:bbbb:cccc:dddd".parse().unwrap();
        let v6_other_subnet: IpAddr = "2001:db8:cafe:1235::1".parse().unwrap();

        assert_eq!(RateLimitKey::from_ip(v6_a), RateLimitKey::from_ip(v6_b));
        assert_ne!(
            RateLimitKey::from_ip(v6_a),
            RateLimitKey::from_ip(v6_other_subnet)
        );

        // Rotating /128 suffixes inside the same /64 still hits the 10-failure lock.
        for i in 0..WRONG_CODE_MAX_FAILURES {
            let rotated: IpAddr = format!("2001:db8:cafe:1234::{i:x}").parse().unwrap();
            assert!(limiter.allows(rotated, now));
            limiter.record_failure(rotated, now);
        }
        assert!(!limiter.allows(v6_b, now));
        assert!(limiter.allows(v6_other_subnet, now));

        // IPv4-mapped IPv6 `::ffff:203.0.113.5` collapses onto IPv4 `203.0.113.5`.
        let v4: IpAddr = "203.0.113.5".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.5".parse().unwrap();
        assert_eq!(RateLimitKey::from_ip(v4), RateLimitKey::from_ip(mapped));
    }

    #[test]
    fn rate_limiters_enforce_bounded_table_capacity_eviction() {
        let wrong = WrongCodeLimiter::with_max_entries(16);
        let lookup = SourceRateLimiter::with_max_entries(3, Duration::from_secs(60), 16);
        let t0 = Instant::now();

        for i in 0..64u16 {
            let ip: IpAddr = format!("2001:db8:1:{i:x}::1").parse().unwrap();
            let t = t0 + Duration::from_millis(u64::from(i));
            wrong.record_failure(ip, t);
            assert!(lookup.check_and_record(ip, t));
            assert!(wrong.len() <= 16);
            assert!(lookup.len() <= 16);
        }
        // Newest /64 remains tracked and hits the 3-req limit on the 4th hit.
        let newest: IpAddr = "2001:db8:1:3f::99".parse().unwrap();
        let t_now = t0 + Duration::from_millis(100);
        assert!(lookup.check_and_record(newest, t_now));
        assert!(lookup.check_and_record(newest, t_now));
        assert!(!lookup.check_and_record(newest, t_now));
    }

    #[test]
    fn wrong_code_lockout_survives_flood_of_unlocked_sources() {
        let wrong = WrongCodeLimiter::with_max_entries(8);
        let t0 = Instant::now();
        let attacker = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        for _ in 0..WRONG_CODE_MAX_FAILURES {
            wrong.record_failure(attacker, t0);
        }
        assert!(!wrong.allows(attacker, t0));

        // Flood 64 distinct unlocked sources (1 failure each) after attacker is locked.
        for i in 1..=64u16 {
            let decoy: IpAddr = format!("2001:db8:beef:{i:x}::1").parse().unwrap();
            wrong.record_failure(decoy, t0 + Duration::from_millis(u64::from(i)));
            assert!(wrong.len() <= 8);
        }

        // Attacker's locked bucket MUST NOT have been evicted by unlocked decoys!
        assert!(
            !wrong.allows(attacker, t0 + Duration::from_secs(1)),
            "locked bucket must survive flood of unlocked sources"
        );
    }

    #[test]
    fn extract_account_token_accepts_x_yq_account_and_bearer() {
        let mut h_custom = HeaderMap::new();
        h_custom.insert(ACCOUNT_TOKEN_HEADER, "tok-custom-123".parse().unwrap());
        assert_eq!(extract_account_token(&h_custom), Some("tok-custom-123"));

        let mut h_bearer = HeaderMap::new();
        h_bearer.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer tok-bearer-456".parse().unwrap(),
        );
        assert_eq!(extract_account_token(&h_bearer), Some("tok-bearer-456"));

        let mut h_lower = HeaderMap::new();
        h_lower.insert(
            axum::http::header::AUTHORIZATION,
            "bearer   tok-lower-789  ".parse().unwrap(),
        );
        assert_eq!(extract_account_token(&h_lower), Some("tok-lower-789"));

        let mut h_bad = HeaderMap::new();
        h_bad.insert(
            axum::http::header::AUTHORIZATION,
            "Basic dXNlcjpwYXNz".parse().unwrap(),
        );
        assert_eq!(extract_account_token(&h_bad), None);
    }
}
