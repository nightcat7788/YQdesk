//! The axum routes and [`run_api`].
//!
//! Every authenticated route verifies the same four signed headers (ruling
//! R-2A-10 for the register step), every wrong credential gets the same
//! constant 401, every body read is size-capped, and every JSON decode error
//! is a 400. The tunables — online window, challenge TTL, time window, nonce
//! TTL, wrong-code limit — are the constants below.

use std::collections::HashMap;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{ConnectInfo, FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh::PublicKey;
use yq_core::directory::{
    API_PREFIX, ChallengeReply, ChallengeRequest, DevicesReply, LookupReply, NonceCache,
    PublishRequest, RegisterReply, RegisterRequest, RelayReply, verify_headers,
};

use crate::account_api;
use crate::auth::{
    self, ChallengeGuard, Signed, SourceRateLimiter, WrongCodeLimiter, client_ip,
    parse_signed_headers, resolve_optional_account,
};
use crate::db::{Db, DbError, DeviceRecord, LookupRow};
use crate::gnb_api;
use crate::relay::{RelayAdmission, RelayHandle, RelayOpts, spawn_relay_with_context};
use crate::share_api::{self, ShareRegistry};
use crate::web_portal::{self, WebPortalRegistry};

/// Presence stays online for this long after the last publish (the
/// heartbeat publishes every 30 s; three missed beats end it).
pub const HEARTBEAT_WINDOW: Duration = Duration::from_secs(90);
/// A challenge is good for two minutes after it is issued.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(120);
/// Widest timestamp difference a signed request may have; enforced by
/// `verify_headers`, which carries its own private copy of the value.
pub const TIME_WINDOW: Duration = Duration::from_secs(30);
/// A used nonce stays remembered for this long; replays inside the window
/// are rejected, and entries older than that are pruned away.
pub const NONCE_TTL: Duration = Duration::from_secs(60);
/// Wrong registration codes tolerated from one source inside the window.
pub const WRONG_CODE_MAX_FAILURES: u32 = 10;
/// The window a source's wrong-code count lives in.
pub const WRONG_CODE_WINDOW: Duration = Duration::from_secs(600);
/// Maximum `/lookup` (and share/web session lookup) requests per source per minute.
pub const LOOKUP_MAX_PER_WINDOW: u32 = 60;
/// Sliding/fixed window duration for `/lookup` enumeration throttling.
pub const LOOKUP_WINDOW: Duration = Duration::from_secs(60);
/// Maximum `/api/v1/gnb/room` lease requests per normalized source (IPv4 `/32`, IPv6 `/64`) per minute.
pub const GNB_ROOM_MAX_PER_WINDOW: u32 = 60;
/// Rate-limiting window for `/api/v1/gnb/room`.
pub const GNB_ROOM_WINDOW: Duration = Duration::from_secs(60);
/// Maximum brand-new GNB rooms created per normalized source per 10-minute window.
pub const GNB_NEW_ROOM_MAX_PER_WINDOW: u32 = 12;
/// Rate-limiting window for brand-new GNB room creation.
pub const GNB_NEW_ROOM_WINDOW: Duration = Duration::from_secs(600);
/// Largest request body accepted on any route.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Maximum number of outstanding challenges kept in memory at once.
pub const MAX_CHALLENGES: usize = 4_096;
/// The `server_config` key holding the registration code's Argon2id hash.
pub const REGISTRATION_HASH_KEY: &str = "registration_hash";

/// One issued challenge: the 32 random bytes and the unix-ms instant they
/// expire at.
type Challenge = (Vec<u8>, u64);

/// Shared state behind the routes: cheap to clone, everything heavy is
/// behind an `Arc`.
#[derive(Clone)]
pub struct ApiState {
    pub(crate) db: Arc<Db>,
    pub(crate) nonces: Arc<NonceCache>,
    /// Challenges currently issued, keyed by the requester's public key
    /// string: one outstanding challenge per key, replaced on re-issue,
    /// dropped once used. Expired entries are pruned on each issue.
    pub(crate) challenges: Arc<Mutex<HashMap<String, Challenge>>>,
    pub(crate) wrong_codes: Arc<WrongCodeLimiter>,
    pub(crate) lookup_limiter: Arc<SourceRateLimiter>,
    pub(crate) gnb_room_limiter: Arc<SourceRateLimiter>,
    pub(crate) gnb_new_room_limiter: Arc<SourceRateLimiter>,
    pub(crate) shares: Arc<ShareRegistry>,
    pub(crate) web_portal: Arc<WebPortalRegistry>,
    pub(crate) preview_listener: bool,
    /// The registration code's Argon2id PHC hash, cached at startup so
    /// `RegistrationGuard` never contends on the SQLite mutex to read it.
    pub(crate) registration_hash: Arc<str>,
    /// Pre-computed Argon2id PHC hash used for timing-safe dummy verification
    /// when `POST /api/v1/account/login` receives an unknown username.
    pub(crate) dummy_password_hash: Arc<str>,
    /// Bounds concurrent Argon2id verifications across the server.
    pub(crate) argon2_permits: Arc<tokio::sync::Semaphore>,
    /// Configured operator public host (`--public-host`), used to advertise
    /// `<public_host>/9001` as the default GNB Public Index when present.
    pub(crate) public_host: Option<String>,
    /// The relay address handed out as-is; `Some` when a public host is
    /// configured.
    pub(crate) relay_url: Option<String>,
    /// The relay HTTP listener's real port while the relay runs — the base
    /// for answering from the request's Host header when no public host is
    /// configured.
    pub(crate) relay_port: Option<u16>,
    /// Trust `X-Forwarded-For` / `X-Real-IP` for per-source rate limiting.
    pub(crate) trust_proxy: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("db: {0}")]
    Db(#[from] crate::db::DbError),
    #[error("http: {0}")]
    Http(String),
    #[error("relay: {0}")]
    Relay(String),
    #[error("registration code hash: {0}")]
    CodeHash(#[from] auth::ArgonError),
    #[error("random source: {0}")]
    Random(getrandom::Error),
}

impl From<getrandom::Error> for ServerError {
    fn from(error: getrandom::Error) -> Self {
        ServerError::Random(error)
    }
}

/// The server's options: where to bind, where the database lives, the
/// registration code, and the embedded relay. `registration_code: None` — or
/// a blank code, which is what an environment variable set to the empty
/// string gives — uses the hash stored in the database (a first run
/// generates the code, stores only its hash and returns the plaintext once).
///
/// Never `derive(Debug)`: the registration code is a secret.
pub struct ServerOpts {
    pub http_bind: SocketAddr,
    pub db_path: PathBuf,
    pub registration_code: Option<String>,
    /// The embedded relay's options; `None` runs no relay.
    pub relay: Option<RelayOpts>,
    /// Whether to read client IP from `X-Forwarded-For` / `X-Real-IP` behind
    /// a reverse proxy. Keep `false` when exposed directly.
    pub trust_proxy: bool,
}

/// A running server: the real address (port 0 filled in), the embedded relay
/// when it runs, and the shutdown handle.
pub struct RunningServer {
    pub http_addr: SocketAddr,
    /// The embedded relay, when it runs; dropping the server stops it.
    pub relay: Option<RelayHandle>,
    web_portal: Arc<WebPortalRegistry>,
    close: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl RunningServer {
    /// Stops accepting connections, shuts down open Web Portal streams so
    /// graceful HTTP drain completes promptly, and joins the serve task.
    pub async fn shutdown(self) {
        let _ = self.close.send(true);
        self.web_portal.shutdown_all("服务器正在重启或关闭").await;
        let _ = self.task.await;
    }
}

/// Serves the API on the given address until [`RunningServer::shutdown`].
/// Library and CLI share this entry point.
pub async fn run_api(opts: ServerOpts) -> Result<(RunningServer, Option<String>), ServerError> {
    let db = Arc::new(Db::open(&opts.db_path)?);
    let relay_admission = RelayAdmission::new();
    let public_host = opts.relay.as_ref().and_then(|r| r.public_host.clone());
    // The relay spawns before the HTTP API binds: a relay bind/TLS failure
    // fails `run_api` before the API serves a single request.
    let relay_handle = match opts.relay {
        Some(relay_opts) => Some(
            spawn_relay_with_context(relay_opts, Some(Arc::clone(&db)), relay_admission.clone())
                .await?,
        ),
        None => None,
    };
    let relay_url = relay_handle
        .as_ref()
        .and_then(|relay| relay.relay_url.clone());
    let relay_port = relay_handle.as_ref().and_then(RelayHandle::http_port);
    // An operator-provided code wins; its hash is written on the first run
    // and whenever the code changes. Without one, the stored hash applies —
    // and only a first run has a plaintext to hand back, exactly once.
    // A blank code is no code: an empty variable or argument must not
    // replace the stored code with one that anybody can present.
    let (registration_hash, plaintext) = match opts
        .registration_code
        .filter(|code| !code.is_empty())
    {
        Some(code) => match db.config_get(REGISTRATION_HASH_KEY)? {
            Some(existing) if auth::verify_registration_code(&existing, &code) => (existing, None),
            _ => {
                let hash = auth::hash_registration_code(&code)?;
                db.config_set(REGISTRATION_HASH_KEY, &hash)?;
                (hash, None)
            }
        },
        None => match db.config_get(REGISTRATION_HASH_KEY)? {
            Some(existing) => (existing, None),
            None => {
                let code = auth::generate_registration_code()?;
                let hash = auth::hash_registration_code(&code)?;
                db.config_set(REGISTRATION_HASH_KEY, &hash)?;
                (hash, Some(code))
            }
        },
    };
    let dummy_password_hash = auth::hash_registration_code("yq-dummy-account-timing-guard")?;
    let state = ApiState {
        db,
        nonces: Arc::new(NonceCache::new(NONCE_TTL)),
        challenges: Arc::new(Mutex::new(HashMap::new())),
        wrong_codes: Arc::new(WrongCodeLimiter::new()),
        lookup_limiter: Arc::new(SourceRateLimiter::new(LOOKUP_MAX_PER_WINDOW, LOOKUP_WINDOW)),
        gnb_room_limiter: Arc::new(SourceRateLimiter::new(
            GNB_ROOM_MAX_PER_WINDOW,
            GNB_ROOM_WINDOW,
        )),
        gnb_new_room_limiter: Arc::new(SourceRateLimiter::new(
            GNB_NEW_ROOM_MAX_PER_WINDOW,
            GNB_NEW_ROOM_WINDOW,
        )),
        shares: Arc::new(ShareRegistry::new()),
        web_portal: Arc::new(WebPortalRegistry::new()),
        preview_listener: opts.http_bind.ip().to_canonical().is_loopback() && !opts.trust_proxy,
        registration_hash: Arc::from(registration_hash),
        dummy_password_hash: Arc::from(dummy_password_hash),
        argon2_permits: Arc::new(tokio::sync::Semaphore::new(auth::MAX_CONCURRENT_ARGON2)),
        public_host,
        relay_url,
        relay_port,
        trust_proxy: opts.trust_proxy,
    };
    let web_portal_handle = Arc::clone(&state.web_portal);
    let devices_path = format!("{API_PREFIX}/devices");
    // A public directory can list devices but cannot proxy a desktop, even
    // when an old client posts directly to the API or follows a share URL.
    let preview = axum::Router::new()
        .route(
            &format!("{API_PREFIX}/share"),
            post(share_api::create_share),
        )
        .route(
            &format!("{API_PREFIX}/share/revoke"),
            post(share_api::revoke_share),
        )
        .route(
            &format!("{API_PREFIX}/share/{{share_token}}"),
            get(share_api::get_share_info),
        )
        .route(
            &format!("{API_PREFIX}/share/{{share_token}}/session"),
            post(share_api::create_share_session),
        )
        .route(
            &format!("{API_PREFIX}/web/sessions"),
            post(web_portal::create_web_session),
        )
        .route(
            &format!("{API_PREFIX}/web/sessions/{{sid}}/stream"),
            get(web_portal::stream_web_session),
        )
        .route(
            &format!("{API_PREFIX}/web/sessions/{{sid}}/action"),
            post(web_portal::web_session_action),
        )
        .route(
            &format!("{API_PREFIX}/web/sessions/{{sid}}/ping"),
            post(web_portal::ping_web_session),
        )
        .route(
            &format!("{API_PREFIX}/web/sessions/{{sid}}/close"),
            post(web_portal::close_web_session),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            web_portal::require_local_preview,
        ));
    let app = axum::Router::new()
        .merge(preview)
        .route("/", get(web_portal::index_html))
        .route("/s/{share_token}", get(web_portal::share_html))
        .route(&format!("{API_PREFIX}/devices/challenge"), post(challenge))
        .route(&devices_path, post(register).get(devices))
        .route(&format!("{API_PREFIX}/devices/{{short_id}}"), get(lookup))
        .route(&format!("{API_PREFIX}/addresses"), post(publish))
        .route(&format!("{API_PREFIX}/lookup/{{short_id}}"), get(lookup))
        .route(&format!("{API_PREFIX}/relay"), get(relay))
        .route(
            &format!("{API_PREFIX}/account/register"),
            post(account_api::account_register),
        )
        .route(
            &format!("{API_PREFIX}/account/login"),
            post(account_api::account_login),
        )
        .route(
            &format!("{API_PREFIX}/account/logout"),
            post(account_api::account_logout),
        )
        .route(
            &format!("{API_PREFIX}/account/devices"),
            get(account_api::account_devices),
        )
        .route(
            &format!("{API_PREFIX}/account/devices/bind"),
            post(account_api::account_bind_device),
        )
        .route(
            &format!("{API_PREFIX}/account/devices/{{short_id}}/unbind"),
            post(account_api::account_unbind_device),
        )
        .route(
            &format!("{API_PREFIX}/account/devices/{{short_id}}/meta"),
            post(account_api::account_device_meta),
        )
        .route(
            &format!("{API_PREFIX}/gnb/account"),
            post(gnb_api::gnb_account),
        )
        .route(&format!("{API_PREFIX}/gnb/room"), post(gnb_api::gnb_room))
        .route("/health", get(health))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(opts.http_bind)
        .await
        .map_err(|e| ServerError::Http(e.to_string()))?;
    let http_addr = listener
        .local_addr()
        .map_err(|e| ServerError::Http(e.to_string()))?;
    let (close, closed) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        let mut closed = closed;
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = closed.changed().await;
        })
        .await
    });
    Ok((
        RunningServer {
            http_addr,
            relay: relay_handle,
            web_portal: web_portal_handle,
            close,
            task,
        },
        plaintext,
    ))
}

/// POST /api/v1/devices/challenge — issues the 32-byte challenge after either
/// a valid `X-YQ-Account` session token or the `X-YQ-Reg` registration code
/// checks out; every rejected credential is the constant 401 (`ChallengeGuard`).
async fn challenge(
    State(state): State<ApiState>,
    _guard: ChallengeGuard,
    req: Request,
) -> Response {
    let (_, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let request: ChallengeRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(_) => return bad_request(),
    };
    if request.public_key.parse::<PublicKey>().is_err() {
        // An unparsable key is an unknown key: the same 401 as a wrong code.
        return unauthorized();
    }
    let mut challenge = [0u8; 32];
    if getrandom::getrandom(&mut challenge).is_err() {
        return internal();
    }
    let now = unix_ms();
    let expires = now + CHALLENGE_TTL.as_millis() as u64;
    {
        let mut cache = state
            .challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        insert_challenge(
            &mut cache,
            request.public_key,
            challenge.to_vec(),
            now,
            expires,
        );
    }
    Json(ChallengeReply {
        challenge_b64: STANDARD.encode(challenge),
        expires_unix_ms: expires,
    })
    .into_response()
}

/// POST /api/v1/devices — the register step (ruling R-2A-10): the four
/// signed headers cover the challenge bytes; the JSON body carries the
/// enrolment data. The challenge is single-use; every credential problem is
/// the constant 401.
async fn register(State(state): State<ApiState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let request: RegisterRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(_) => return bad_request(),
    };
    // The challenge this key was issued, if any.
    let issued = {
        let cache = state
            .challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.get(&request.public_key).cloned()
    };
    let Some((challenge_bytes, expires)) = issued else {
        return unauthorized();
    };
    let Ok((public, headers)) = parse_signed_headers(&parts) else {
        return unauthorized();
    };
    // The header's id and the body's key are the same value, or refused.
    if headers.id != request.public_key {
        return unauthorized();
    }
    // The body must echo the issued challenge bytes.
    let Ok(echoed) = STANDARD.decode(&request.challenge_b64) else {
        return unauthorized();
    };
    if echoed != challenge_bytes {
        return unauthorized();
    }
    if unix_ms() > expires {
        state
            .challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request.public_key);
        return unauthorized();
    }
    // The signature covers the challenge bytes the server issued.
    if verify_headers(
        &public,
        &headers,
        "POST",
        parts.uri.path(),
        &challenge_bytes,
        unix_ms(),
        &state.nonces,
    )
    .is_err()
    {
        return unauthorized();
    }
    // Consume the challenge atomically so two concurrent requests signing the
    // same challenge with different nonces cannot both pass.
    let consumed = {
        let mut cache = state
            .challenges
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match cache.get(&request.public_key) {
            Some((bytes, _)) if bytes == &challenge_bytes => {
                cache.remove(&request.public_key);
                true
            }
            _ => false,
        }
    };
    if !consumed {
        return unauthorized();
    }
    let db = Arc::clone(&state.db);
    let key = *public.as_bytes();
    let name = request.name;
    let platform = request.platform;
    let (short_id, _is_new) =
        match tokio::task::spawn_blocking(move || db.register(&key, &name, &platform)).await {
            Ok(Ok(registered)) => registered,
            Ok(Err(_)) | Err(_) => return internal(),
        };
    Json(RegisterReply { short_id }).into_response()
}

/// POST /api/v1/addresses — the publish, which is also the heartbeat.
async fn publish(State(state): State<ApiState>, signed: Signed) -> Response {
    let request: PublishRequest = match serde_json::from_slice(&signed.body) {
        Ok(request) => request,
        Err(_) => return bad_request(),
    };
    if *request.endpoint_addr.id.as_bytes() != signed.device.public_key {
        return bad_request();
    }
    let addr_json = match serde_json::to_string(&request.endpoint_addr) {
        Ok(json) => json,
        Err(_) => return internal(),
    };
    let db = Arc::clone(&state.db);
    let device_id = signed.device.id;
    let now = unix_ms();
    match tokio::task::spawn_blocking(move || db.upsert_presence(device_id, &addr_json, now)).await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(_)) | Err(_) => internal(),
    }
}

/// GET /api/v1/lookup/{short_id} (and GET /api/v1/devices/{short_id}) — the
/// short ID's key, name and presence; an unknown short ID is a 404.
/// Rate-limited per normalized IPv4 `/32` or IPv6 `/64` source (`<= 8,192` buckets).
async fn lookup(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(short_id): Path<String>,
    req: Request,
) -> Response {
    let caller = {
        let (parts, body) = req.into_parts();
        let src = client_ip(&parts, peer.ip(), state.trust_proxy);
        if !state.lookup_limiter.check_and_record(src, Instant::now()) {
            return too_many_requests();
        }
        let rebuilt = Request::from_parts(parts, body);
        match Signed::from_request(rebuilt, &state).await {
            Ok(signed) => signed.device,
            Err(resp) => return resp,
        }
    };
    let db = Arc::clone(&state.db);
    let lookup_id = short_id.clone();
    let now = unix_ms();
    let row = match tokio::task::spawn_blocking(move || {
        let has_accounts = db.has_any_account()?;
        let row = db.lookup(&lookup_id, now, HEARTBEAT_WINDOW)?;
        Ok::<_, DbError>(row.filter(|row| lookup_allowed(&caller, row, has_accounts)))
    })
    .await
    {
        Ok(Ok(row)) => row,
        Ok(Err(_)) | Err(_) => return internal(),
    };
    let Some(row) = row else {
        return not_found();
    };
    let Ok(public) = PublicKey::from_bytes(&row.public_key) else {
        return internal();
    };
    let endpoint_addr = row
        .addr_json
        .and_then(|json| serde_json::from_str(&json).ok());
    Json(LookupReply {
        public_key: public.to_string(),
        short_id,
        name: row.name,
        online: row.online,
        endpoint_addr,
        last_seen_unix_ms: row.last_seen_unix_ms,
    })
    .into_response()
}

/// Mirrors `/devices` tenant isolation without turning an ID's existence into
/// an oracle: cross-tenant and unavailable lookups all use the same 404.
fn lookup_allowed(caller: &DeviceRecord, row: &LookupRow, has_accounts: bool) -> bool {
    match row.account_id {
        Some(account_id) => caller.account_id == Some(account_id),
        None if !has_accounts => true,
        None => caller.id == row.device_id,
    }
}

/// GET /api/v1/devices — lists visible devices with strict tenant isolation
/// once any account exists:
/// 1. Valid `X-YQ-Account` header -> only devices bound to that account
///    (invalid/expired `X-YQ-Account` -> 401).
/// 2. No `X-YQ-Account`, caller device bound to an account -> only devices
///    bound to `signed.device.account_id`.
/// 3. No `X-YQ-Account`, caller unbound, `accounts` table is empty -> legacy
///    single-tenant private server mode (all registered devices).
/// 4. No `X-YQ-Account`, caller unbound, `accounts` table non-empty -> only
///    the caller device itself (zero cross-tenant leakage).
async fn devices(State(state): State<ApiState>, headers: HeaderMap, signed: Signed) -> Response {
    let token_account = match resolve_optional_account(&headers, &state).await {
        Ok(acct) => acct,
        Err(resp) => return resp,
    };
    let effective_account_id = token_account.map(|a| a.id).or(signed.device.account_id);
    let caller_device_id = signed.device.id;
    let db = Arc::clone(&state.db);
    let now = unix_ms();
    let devices = match tokio::task::spawn_blocking(move || {
        if let Some(account_id) = effective_account_id {
            db.devices_for_account(account_id, now, HEARTBEAT_WINDOW)
        } else if !db.has_any_account()? {
            db.devices(now, HEARTBEAT_WINDOW)
        } else {
            Ok(db
                .device_row_by_id(caller_device_id, now, HEARTBEAT_WINDOW)?
                .into_iter()
                .collect())
        }
    })
    .await
    {
        Ok(Ok(devices)) => devices,
        Ok(Err(_)) | Err(_) => return internal(),
    };
    Json(DevicesReply { devices }).into_response()
}

/// GET /api/v1/relay — the relay address. With a configured public host the
/// stored URL is handed out as-is; without one, the address is built from
/// the request's Host header (host part) and the relay's real port. `None`
/// while no relay runs.
async fn relay(State(state): State<ApiState>, headers: HeaderMap, _signed: Signed) -> Response {
    let relay_url = match (&state.relay_url, state.relay_port) {
        (Some(url), _) => Some(url.clone()),
        (None, Some(port)) => host_of(&headers).map(|host| format!("http://{host}:{port}")),
        (None, None) => None,
    };
    Json(RelayReply { relay_url }).into_response()
}

/// Inserts a newly issued challenge into `cache`, pruning expired entries
/// first and evicting the entry with the earliest expiry whenever inserting a
/// new key would exceed [`MAX_CHALLENGES`].
fn insert_challenge(
    cache: &mut HashMap<String, Challenge>,
    key: String,
    challenge: Vec<u8>,
    now: u64,
    expires: u64,
) {
    cache.retain(|_, (_, exp)| *exp > now);
    while !cache.contains_key(&key) && cache.len() >= MAX_CHALLENGES {
        let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, (_, exp))| *exp)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        cache.remove(&oldest_key);
    }
    cache.insert(key, (challenge, expires));
}

/// Validates a standard RFC 1123 DNS hostname (1..=253 bytes; labels 1..=63
/// ASCII alphanumerics or interior hyphens).
fn is_valid_rfc1123_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

/// The host part of the request's `Host` header, port stripped and strictly
/// validated as an IPv4 address, IPv6 literal, or RFC 1123 hostname ready for
/// `http://{host}:{port}` (IPv6 literals — whether bracketed or bare like
/// `::1` / `2001:db8::1` — are returned with brackets). `None` when the header
/// is missing, unreadable, or contains invalid/unsafe characters.
fn host_of(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(axum::http::header::HOST)?.to_str().ok()?.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(rest) = value.strip_prefix('[') {
        let close = rest.find(']')?;
        let inner = &rest[..close];
        if inner.parse::<Ipv6Addr>().is_err() {
            return None;
        }
        let after = &rest[close + 1..];
        if after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|port| port.parse::<u16>().is_ok())
        {
            return Some(format!("[{inner}]"));
        }
        return None;
    }
    let colon_count = value.bytes().filter(|&b| b == b':').count();
    if colon_count > 1 {
        return value.parse::<Ipv6Addr>().ok().map(|_| format!("[{value}]"));
    }
    let host = match value.split_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        Some(_) => return None,
        None => value,
    };
    if host.parse::<std::net::Ipv4Addr>().is_ok() || is_valid_rfc1123_hostname(host) {
        Some(host.to_string())
    } else {
        None
    }
}

/// GET /health — the compose health check's target.
async fn health() -> &'static str {
    "ok"
}

/// The one 401: every wrong credential — a bad registration code, an unknown
/// key, a stale timestamp, a replayed nonce, a bad signature — answers with
/// exactly this status and body (Review Focus 7).
pub(crate) fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
}

/// Authenticated caller lacks ownership/permission for the requested resource.
pub(crate) fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "forbidden").into_response()
}

/// Malformed JSON (or an unreadable body) on any route.
pub(crate) fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "bad request").into_response()
}

/// An unknown short ID.
pub(crate) fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// A duplicate unique resource (such as an already-registered username).
pub(crate) fn conflict() -> Response {
    (StatusCode::CONFLICT, "conflict").into_response()
}

/// Rate limit exceeded (`429 Too Many Requests`).
pub(crate) fn too_many_requests() -> Response {
    (StatusCode::TOO_MANY_REQUESTS, "too many requests").into_response()
}

/// A storage or randomness failure: nothing about the request was wrong.
pub(crate) fn internal() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
}

/// Reads the request body up to [`MAX_BODY_BYTES`]; anything longer, or a
/// body that cannot be read, is rejected the same way on every route.
pub(crate) async fn read_body(body: axum::body::Body) -> Result<axum::body::Bytes, Response> {
    axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| bad_request())
}

/// Current wall-clock time in unix milliseconds.
pub(crate) fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with_host(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            HeaderValue::from_str(host).expect("host header"),
        );
        headers
    }

    #[test]
    fn host_of_formats_ipv4_domain_and_ipv6_hosts() {
        assert_eq!(
            host_of(&headers_with_host("127.0.0.1:8710")).as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            host_of(&headers_with_host("relay.example.com:8710")).as_deref(),
            Some("relay.example.com")
        );
        assert_eq!(
            host_of(&headers_with_host("relay.example.com")).as_deref(),
            Some("relay.example.com")
        );
        assert_eq!(
            host_of(&headers_with_host("[::1]:8710")).as_deref(),
            Some("[::1]")
        );
        assert_eq!(
            host_of(&headers_with_host("[::1]")).as_deref(),
            Some("[::1]")
        );
        assert_eq!(host_of(&headers_with_host("::1")).as_deref(), Some("[::1]"));
        assert_eq!(
            host_of(&headers_with_host("2001:db8::1")).as_deref(),
            Some("[2001:db8::1]")
        );
        assert_eq!(
            host_of(&headers_with_host("[2001:db8::1]:8710")).as_deref(),
            Some("[2001:db8::1]")
        );
        assert_eq!(host_of(&headers_with_host("")), None);
        assert_eq!(host_of(&headers_with_host(":8710")), None);
        assert_eq!(host_of(&headers_with_host("[]:8710")), None);
        assert_eq!(host_of(&headers_with_host("example.com:notaport")), None);
        assert_eq!(host_of(&headers_with_host("evil.com/path:8710")), None);
        assert_eq!(host_of(&headers_with_host("user@evil.com:8710")), None);
        assert_eq!(host_of(&headers_with_host("[not-an-ipv6]:8710")), None);
        assert_eq!(host_of(&headers_with_host("-bad.example.com")), None);
        assert_eq!(host_of(&headers_with_host("a..b.com")), None);
        assert_eq!(host_of(&headers_with_host("example.com:99999")), None);
    }

    #[test]
    fn challenges_cache_evicts_earliest_expiry_at_cap() {
        let mut cache = HashMap::new();
        let now = 1_000u64;
        for i in 0..MAX_CHALLENGES {
            insert_challenge(
                &mut cache,
                format!("key-{i}"),
                vec![i as u8],
                now,
                now + 10_000 + i as u64,
            );
        }
        assert_eq!(cache.len(), MAX_CHALLENGES);

        // Re-issuing an existing key does not evict another entry.
        insert_challenge(&mut cache, "key-1".to_string(), vec![99], now, now + 99_999);
        assert_eq!(cache.len(), MAX_CHALLENGES);
        assert!(cache.contains_key("key-0"));

        // Inserting a brand-new key evicts key-0 (earliest expiry).
        insert_challenge(
            &mut cache,
            "key-new".to_string(),
            vec![42],
            now,
            now + 50_000,
        );
        assert_eq!(cache.len(), MAX_CHALLENGES);
        assert!(!cache.contains_key("key-0"));
        assert!(cache.contains_key("key-new"));
    }
}
