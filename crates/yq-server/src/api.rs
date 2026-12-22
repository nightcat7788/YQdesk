//! The axum routes and [`run_api`].
//!
//! Every authenticated route verifies the same four signed headers (ruling
//! R-2A-10 for the register step), every wrong credential gets the same
//! constant 401, every body read is size-capped, and every JSON decode error
//! is a 400. The tunables — online window, challenge TTL, time window, nonce
//! TTL, wrong-code limit — are the constants below.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path, Request, State};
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

use crate::auth::{self, RegistrationGuard, Signed, WrongCodeLimiter, parse_signed_headers};
use crate::db::Db;
use crate::relay::{RelayHandle, RelayOpts, spawn_relay};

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
/// Largest request body accepted on any route.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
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
    /// The relay address handed out as-is; `Some` when a public host is
    /// configured.
    pub(crate) relay_url: Option<String>,
    /// The relay HTTP listener's real port while the relay runs — the base
    /// for answering from the request's Host header when no public host is
    /// configured.
    pub(crate) relay_port: Option<u16>,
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
}

/// A running server: the real address (port 0 filled in), the embedded relay
/// when it runs, and the shutdown handle.
pub struct RunningServer {
    pub http_addr: SocketAddr,
    /// The embedded relay, when it runs; dropping the server stops it.
    pub relay: Option<RelayHandle>,
    close: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl RunningServer {
    /// Stops accepting connections, lets the in-flight ones finish and joins
    /// the serve task.
    pub async fn shutdown(self) {
        let _ = self.close.send(true);
        let _ = self.task.await;
    }
}

/// Serves the API on the given address until [`RunningServer::shutdown`].
/// Library and CLI share this entry point.
pub async fn run_api(opts: ServerOpts) -> Result<(RunningServer, Option<String>), ServerError> {
    // The relay spawns before anything else: a relay bind failure fails the
    // call before the API serves a single request.
    let relay_handle = match opts.relay {
        Some(relay_opts) => Some(spawn_relay(relay_opts).await?),
        None => None,
    };
    let relay_url = relay_handle
        .as_ref()
        .and_then(|relay| relay.relay_url.clone());
    let relay_port = relay_handle.as_ref().and_then(RelayHandle::http_port);
    let db = Db::open(&opts.db_path)?;
    // An operator-provided code wins; its hash is written on the first run
    // and whenever the code changes. Without one, the stored hash applies —
    // and only a first run has a plaintext to hand back, exactly once.
    // A blank code is no code: an empty variable or argument must not
    // replace the stored code with one that anybody can present.
    let plaintext = match opts.registration_code.filter(|code| !code.is_empty()) {
        Some(code) => {
            if !db.registration_hash_matches(&code) {
                let hash = auth::hash_registration_code(&code)?;
                db.config_set(REGISTRATION_HASH_KEY, &hash)?;
            }
            None
        }
        None => match db.config_get(REGISTRATION_HASH_KEY)? {
            Some(_) => None,
            None => {
                let code = auth::generate_registration_code()?;
                let hash = auth::hash_registration_code(&code)?;
                db.config_set(REGISTRATION_HASH_KEY, &hash)?;
                Some(code)
            }
        },
    };
    let state = ApiState {
        db: Arc::new(db),
        nonces: Arc::new(NonceCache::new(NONCE_TTL)),
        challenges: Arc::new(Mutex::new(HashMap::new())),
        wrong_codes: Arc::new(WrongCodeLimiter::new()),
        relay_url,
        relay_port,
    };
    let devices_path = format!("{API_PREFIX}/devices");
    let app = axum::Router::new()
        .route(&format!("{API_PREFIX}/devices/challenge"), post(challenge))
        .route(&devices_path, post(register).get(devices))
        .route(&format!("{API_PREFIX}/addresses"), post(publish))
        .route(&format!("{API_PREFIX}/lookup/{{short_id}}"), get(lookup))
        .route(&format!("{API_PREFIX}/relay"), get(relay))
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
            close,
            task,
        },
        plaintext,
    ))
}

/// POST /api/v1/devices/challenge — issues the 32-byte challenge after the
/// registration code checks out; every rejected credential is the constant
/// 401 (RegistrationGuard).
async fn challenge(
    State(state): State<ApiState>,
    _guard: RegistrationGuard,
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
        cache.retain(|_, (_, expires)| *expires > now);
        cache.insert(request.public_key, (challenge.to_vec(), expires));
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
    // A used challenge is dropped.
    state
        .challenges
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&request.public_key);
    let (short_id, _is_new) =
        match state
            .db
            .register(public.as_bytes(), &request.name, &request.platform)
        {
            Ok(registered) => registered,
            Err(_) => return internal(),
        };
    Json(RegisterReply { short_id }).into_response()
}

/// POST /api/v1/addresses — the publish, which is also the heartbeat.
async fn publish(State(state): State<ApiState>, signed: Signed) -> Response {
    let request: PublishRequest = match serde_json::from_slice(&signed.body) {
        Ok(request) => request,
        Err(_) => return bad_request(),
    };
    let addr_json = match serde_json::to_string(&request.endpoint_addr) {
        Ok(json) => json,
        Err(_) => return internal(),
    };
    if state
        .db
        .upsert_presence(signed.device.id, &addr_json, unix_ms())
        .is_err()
    {
        return internal();
    }
    StatusCode::NO_CONTENT.into_response()
}

/// GET /api/v1/lookup/{short_id} — the short ID's key, name and presence;
/// an unknown short ID is a 404.
async fn lookup(
    State(state): State<ApiState>,
    Path(short_id): Path<String>,
    _signed: Signed,
) -> Response {
    let row = match state.db.lookup(&short_id, unix_ms(), HEARTBEAT_WINDOW) {
        Ok(row) => row,
        Err(_) => return internal(),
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

/// GET /api/v1/devices — every registered device with its online state.
async fn devices(State(state): State<ApiState>, _signed: Signed) -> Response {
    let devices = match state.db.devices(unix_ms(), HEARTBEAT_WINDOW) {
        Ok(devices) => devices,
        Err(_) => return internal(),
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

/// The host part of the request's `Host` header, port stripped (an IPv6
/// literal keeps its brackets: `[::1]:8710` splits the same way). `None`
/// when the header is missing or unreadable.
fn host_of(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(axum::http::header::HOST)?.to_str().ok()?.trim();
    let host = match value.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => value,
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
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

/// Malformed JSON (or an unreadable body) on any route.
pub(crate) fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "bad request").into_response()
}

/// An unknown short ID.
pub(crate) fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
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
