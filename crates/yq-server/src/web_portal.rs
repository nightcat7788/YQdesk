//! Built-in zero-install WebCodecs remote-control gateway and single-page
//! workspace (`GET /`, `GET /s/{share_token}`, `/api/v1/web/sessions/*`).
//!
//! Security & resource invariants:
//! - Hard concurrency ceiling of [`MAX_WEB_SESSIONS`] (`32`) temporary
//!   `iroh::Endpoint` + `ControllerSession` instances across the server.
//! - Idle sessions with no active `/stream` reader or heartbeat for
//!   [`WEB_SESSION_IDLE_TIMEOUT`] (`45 s`) are automatically destroyed.
//! - Every `/api/v1/web/sessions/{sid}/*` endpoint requires
//!   `Authorization: Bearer <session_secret>` verified in constant time against
//!   a per-session 32-byte random secret's SHA-256 digest.
//! - Guest sessions established through `/s/{share_token}` dial with
//!   `permission::VIEW` hard-locked, never open an `InputSender`, immediately
//!   sever active streams when `revoke_tx` fires or TTL expires, and
//!   unconditionally reject all `/action` requests with `403 Forbidden`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::{BufMut, Bytes, BytesMut};
use futures_core::Stream;
use iroh::{EndpointAddr, PublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use yq_core::clock::monotonic_ns;
use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, CursorShape, DisplayEntry, FEATURE_CURSOR_SHAPE,
    FEATURE_MULTI_DISPLAY, FEATURE_QUALITY_TIER, FEATURE_TERMINAL, InputEvent, InputKind,
    MouseButton, QualityTier, ReceiverReport, StreamReport, permission,
};
use yq_core::transport::controller::{
    CONNECT_TIMEOUT, ConnectError, ControllerSession, InputSender, PasswordInput,
    connect_controller_addr_within,
};
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};

use crate::api::{
    ApiState, HEARTBEAT_WINDOW, bad_request, internal, not_found, read_body, too_many_requests,
    unauthorized, unix_ms,
};
use crate::auth::{RateLimitKey, WrongCodeAttempt, client_ip};
use crate::relay::EphemeralRelayKeyGuard;
use crate::share_api::ShareEntry;

const INDEX_HTML: &str = include_str!("web/index.html");

/// Maximum concurrent active Web gateway sessions across the server.
pub const MAX_WEB_SESSIONS: usize = 32;
/// Maximum concurrent in-flight `/api/v1/web/sessions` connect attempts per source.
pub const MAX_CONCURRENT_CONNECTS_PER_SOURCE: usize = 2;
/// Maximum concurrent `/stream` subscribers per normal Web session.
pub const MAX_STREAMS_PER_SESSION: usize = 4;
/// Maximum concurrent `/stream` subscribers per shared read-only guest session.
pub const MAX_STREAMS_PER_SHARE_SESSION: usize = 16;
/// Maximum distinct guest bearer secrets tracked on one shared guest session.
const MAX_SHARE_GUEST_SECRETS: usize = 64;
/// Idle timeout after which a Web session with no active stream or heartbeat is reaped.
pub const WEB_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// Per-subscriber outbound chunk queue capacity (bounds memory for slow browsers).
const SUBSCRIBER_QUEUE_CAP: usize = 32;
/// Maximum retained UTF-8 terminal backlog replayed when a stream attaches (64 KiB).
const TERMINAL_BACKLOG_MAX: usize = 64 * 1024;
/// Maximum bytes per `InputKind::Text` event.
const TEXT_CHUNK_MAX: usize = 1024;
/// Maximum bytes per `ControlMessage::TerminalData` input frame.
const TERM_INPUT_MAX: usize = 16 * 1024;

/// Binary stream chunk kind: H.264 Annex-B video frame (`flags & 1` = keyframe).
pub const FRAME_KIND_VIDEO: u8 = 0x01;
/// Binary stream chunk kind: UTF-8 JSON metadata event.
pub const FRAME_KIND_META: u8 = 0x02;
/// Binary stream chunk kind: UTF-8 CSS cursor keyword (`0ms` local cursor).
pub const FRAME_KIND_CURSOR: u8 = 0x03;
/// Binary stream chunk kind: terminal data (`flags == 0` raw UTF-8, `flags == 1` JSON status).
pub const FRAME_KIND_TERMINAL: u8 = 0x04;
/// Binary stream chunk kind: keepalive ping (empty payload).
pub const FRAME_KIND_PING: u8 = 0x05;

/// Features announced by the Web Portal gateway: deliberately excludes
/// `FEATURE_FEC` and `FEATURE_TRUE_COLOR_444` so controlled peers always send
/// single-stream H.264 frames directly to `next_frame_stream()`.
const WEB_GATEWAY_FEATURES: u64 =
    FEATURE_MULTI_DISPLAY | FEATURE_QUALITY_TIER | FEATURE_TERMINAL | FEATURE_CURSOR_SHAPE;

/// Packs `[kind: u8][flags: u8][ts_ms: u32 LE][len: u32 LE][payload]` into `Bytes`.
pub fn pack_stream_frame(kind: u8, flags: u8, ts_ms: u32, payload: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(10 + payload.len());
    buf.put_u8(kind);
    buf.put_u8(flags);
    buf.put_u32_le(ts_ms);
    buf.put_u32_le(payload.len() as u32);
    buf.extend_from_slice(payload);
    buf.freeze()
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.trim().split_once(' ')?;
    if scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty() && token.len() <= 256 {
        Some(token.trim())
    } else {
        None
    }
}

fn random_b64_token<const N: usize>() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WebDisplayDto {
    id: u8,
    name: String,
    width: u16,
    height: u16,
    primary: bool,
}

impl From<&DisplayEntry> for WebDisplayDto {
    fn from(d: &DisplayEntry) -> Self {
        Self {
            id: d.info.display_id,
            name: d.name.clone(),
            width: d.info.width,
            height: d.info.height,
            primary: d.x == 0 && d.y == 0,
        }
    }
}

#[derive(Clone)]
struct SessionMetaState {
    width: u16,
    height: u16,
    quality_tier: String,
    displays: Vec<WebDisplayDto>,
}

/// Live server-managed Web remote session.
pub struct WebSession {
    pub session_id: String,
    secret_hashes: Mutex<Vec<[u8; 32]>>,
    share_token: Option<String>,
    pub codec: String,
    pub read_only: bool,
    pub is_share_guest: bool,
    pub device_name: String,
    pub short_id: String,
    pub expires_unix_ms: Option<u64>,
    node: Option<NodeEndpoint>,
    controller: Option<Arc<ControllerSession>>,
    input: Option<InputSender>,
    input_seq: AtomicU32,
    active_term_id: AtomicU32,
    next_term_id: AtomicU32,
    closed: AtomicBool,
    closed_tx: watch::Sender<bool>,
    last_activity_ms: AtomicU64,
    active_streams: AtomicUsize,
    meta: Mutex<SessionMetaState>,
    latest_cursor: Mutex<String>,
    latest_keyframe: Mutex<Option<Bytes>>,
    terminal_backlog: Mutex<String>,
    subscribers: Mutex<Vec<mpsc::Sender<Bytes>>>,
    _permit: OwnedSemaphorePermit,
    _relay_guard: Option<EphemeralRelayKeyGuard>,
}

impl WebSession {
    fn verify_bearer(&self, headers: &HeaderMap) -> bool {
        let Some(token) = extract_bearer_token(headers) else {
            return false;
        };
        let got = hash_secret(token);
        let hashes = self
            .secret_hashes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hashes.iter().any(|h| ct_eq_32(h, &got))
    }

    fn revoke_bearer_hash(&self, headers: &HeaderMap) -> usize {
        let Some(token) = extract_bearer_token(headers) else {
            return self
                .secret_hashes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len();
        };
        let got = hash_secret(token);
        let mut hashes = self
            .secret_hashes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hashes.retain(|h| !ct_eq_32(h, &got));
        hashes.len()
    }

    fn add_guest_secret(&self) -> Result<String, getrandom::Error> {
        let secret = random_b64_token::<32>()?;
        let hash = hash_secret(&secret);
        let mut hashes = self
            .secret_hashes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if hashes.len() >= MAX_SHARE_GUEST_SECRETS {
            hashes.remove(0);
        }
        hashes.push(hash);
        Ok(secret)
    }

    fn max_streams(&self) -> usize {
        if self.is_share_guest {
            MAX_STREAMS_PER_SHARE_SESSION
        } else {
            MAX_STREAMS_PER_SESSION
        }
    }

    fn try_acquire_stream_slot(&self) -> bool {
        let max = self.max_streams();
        let mut cur = self.active_streams.load(Ordering::Acquire);
        loop {
            if cur >= max {
                return false;
            }
            match self.active_streams.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(next) => cur = next,
            }
        }
    }

    fn touch(&self) {
        self.last_activity_ms.store(unix_ms(), Ordering::Relaxed);
    }

    fn is_idle_expired(&self, now_ms: u64, idle_timeout: Duration) -> bool {
        if self.active_streams.load(Ordering::Acquire) > 0 {
            return false;
        }
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        now_ms.saturating_sub(last) >= idle_timeout.as_millis() as u64
    }

    fn broadcast_frame(&self, frame: Bytes, is_video_delta: bool) -> bool {
        let mut dropped_any_video = false;
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        subs.retain(|tx| match tx.try_send(frame.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                if is_video_delta {
                    dropped_any_video = true;
                }
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
        dropped_any_video
    }

    fn subscribe_stream(&self) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
        // Replay welcome metadata, cursor, cached keyframe, and terminal backlog.
        let welcome_json = {
            let m = self.meta.lock().unwrap_or_else(PoisonError::into_inner);
            serde_json::json!({
                "type": "welcome",
                "width": m.width,
                "height": m.height,
                "qualityTier": m.quality_tier,
                "displays": m.displays,
                "readOnly": self.read_only,
                "isShare": self.is_share_guest,
                "deviceName": self.device_name,
                "shortId": self.short_id,
                "expiresUnixMs": self.expires_unix_ms,
            })
            .to_string()
        };
        let _ = tx.try_send(pack_stream_frame(
            FRAME_KIND_META,
            0,
            0,
            welcome_json.as_bytes(),
        ));
        let cursor = self
            .latest_cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let _ = tx.try_send(pack_stream_frame(
            FRAME_KIND_CURSOR,
            0,
            0,
            cursor.as_bytes(),
        ));
        if let Some(kf_frame) = self
            .latest_keyframe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            let _ = tx.try_send(kf_frame);
        }
        let backlog = self
            .terminal_backlog
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !backlog.is_empty() {
            let _ = tx.try_send(pack_stream_frame(
                FRAME_KIND_TERMINAL,
                0,
                0,
                backlog.as_bytes(),
            ));
        }
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(tx);
        rx
    }

    async fn shutdown_transport(&self, reason: &str) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let closed_payload = serde_json::json!({
            "type": "closed",
            "reason": reason,
        })
        .to_string();
        let frame = pack_stream_frame(FRAME_KIND_META, 0, 0, closed_payload.as_bytes());
        {
            let mut subs = self
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for tx in subs.drain(..) {
                let _ = tx.try_send(frame.clone());
            }
        }
        let _ = self.closed_tx.send(true);
        if let Some(ctrl) = &self.controller {
            let term_id = self.active_term_id.swap(0, Ordering::AcqRel);
            if term_id != 0 {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalClose { term_id })
                    .await;
            }
        }
        if let Some(node) = &self.node {
            node.endpoint.close().await;
        }
    }
}

/// RAII guard for per-source concurrent Web connect throttling.
struct SourceConnectGuard {
    registry: Arc<WebPortalRegistry>,
    key: RateLimitKey,
}

impl Drop for SourceConnectGuard {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .connecting_by_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cnt) = map.get_mut(&self.key) {
            *cnt = cnt.saturating_sub(1);
            if *cnt == 0 {
                map.remove(&self.key);
            }
        }
    }
}

/// Server-wide registry of active Web remote-control and share viewer sessions.
pub struct WebPortalRegistry {
    slots: Arc<Semaphore>,
    idle_timeout: Duration,
    sessions: Mutex<HashMap<String, Arc<WebSession>>>,
    share_sessions: Mutex<HashMap<String, String>>,
    share_dial_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    connecting_by_source: Mutex<HashMap<RateLimitKey, usize>>,
}

impl WebPortalRegistry {
    pub fn new() -> Self {
        Self::with_limits(MAX_WEB_SESSIONS, WEB_SESSION_IDLE_TIMEOUT)
    }

    pub fn with_limits(max_sessions: usize, idle_timeout: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(max_sessions.max(1))),
            idle_timeout,
            sessions: Mutex::new(HashMap::new()),
            share_sessions: Mutex::new(HashMap::new()),
            share_dial_locks: Mutex::new(HashMap::new()),
            connecting_by_source: Mutex::new(HashMap::new()),
        }
    }

    fn try_begin_source_connect(
        self: &Arc<Self>,
        source: std::net::IpAddr,
    ) -> Option<SourceConnectGuard> {
        let key = RateLimitKey::from_ip(source);
        let mut map = self
            .connecting_by_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let cnt = map.entry(key).or_insert(0);
        if *cnt >= MAX_CONCURRENT_CONNECTS_PER_SOURCE {
            return None;
        }
        *cnt += 1;
        Some(SourceConnectGuard {
            registry: Arc::clone(self),
            key,
        })
    }

    fn share_dial_lock(&self, share_token: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .share_dial_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(share_token.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn get_by_share_token(&self, share_token: &str) -> Option<Arc<WebSession>> {
        let sid = self
            .share_sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(share_token)
            .cloned()?;
        let session = self.get(&sid)?;
        if session.closed.load(Ordering::Acquire) {
            return None;
        }
        Some(session)
    }

    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn get(&self, sid: &str) -> Option<Arc<WebSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(sid)
            .cloned()
    }

    fn remove(&self, sid: &str) -> Option<Arc<WebSession>> {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(sid);
        if let Some(ref sess) = removed
            && let Some(ref token) = sess.share_token
        {
            let mut shares = self
                .share_sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if shares.get(token).is_some_and(|s| s == sid) {
                shares.remove(token);
            }
            drop(shares);
            self.share_dial_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(token);
        }
        removed
    }

    async fn reap_idle_now(&self) {
        let now = unix_ms();
        let stale: Vec<Arc<WebSession>> = {
            let ids: Vec<String> = {
                let map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
                map.iter()
                    .filter(|(_, s)| s.is_idle_expired(now, self.idle_timeout))
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            ids.into_iter().filter_map(|id| self.remove(&id)).collect()
        };
        for s in stale {
            s.shutdown_transport("会话空闲超时已自动断开").await;
        }
    }

    /// Injects a lightweight transport-less session for HTTP handler tests
    /// (such as share-revoke immediate stream cutoff and `403` action rejection).
    pub fn insert_headless_session_for_test(
        self: &Arc<Self>,
        read_only: bool,
        is_share_guest: bool,
        device_name: String,
        short_id: String,
        expires_unix_ms: Option<u64>,
        share_revoke_rx: Option<watch::Receiver<bool>>,
    ) -> Result<(String, String), String> {
        let permit = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|_| "web session limit reached".to_owned())?;
        let session_id = random_b64_token::<16>().map_err(|e| e.to_string())?;
        let session_secret = random_b64_token::<32>().map_err(|e| e.to_string())?;
        let (closed_tx, closed_rx) = watch::channel(false);
        let session = Arc::new(WebSession {
            session_id: session_id.clone(),
            secret_hashes: Mutex::new(vec![hash_secret(&session_secret)]),
            share_token: None,
            codec: "h264".to_owned(),
            read_only: read_only || is_share_guest,
            is_share_guest,
            device_name,
            short_id,
            expires_unix_ms,
            node: None,
            controller: None,
            input: None,
            input_seq: AtomicU32::new(1),
            active_term_id: AtomicU32::new(0),
            next_term_id: AtomicU32::new(1),
            closed: AtomicBool::new(false),
            closed_tx,
            last_activity_ms: AtomicU64::new(unix_ms()),
            active_streams: AtomicUsize::new(0),
            meta: Mutex::new(SessionMetaState {
                width: 1920,
                height: 1080,
                quality_tier: "hd".to_owned(),
                displays: Vec::new(),
            }),
            latest_cursor: Mutex::new("default".to_owned()),
            latest_keyframe: Mutex::new(None),
            terminal_backlog: Mutex::new(String::new()),
            subscribers: Mutex::new(Vec::new()),
            _permit: permit,
            _relay_guard: None,
        });
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session_id.clone(), Arc::clone(&session));
        spawn_lifecycle_watcher(
            Arc::clone(self),
            session,
            closed_rx,
            share_revoke_rx,
            self.idle_timeout,
        );
        Ok((session_id, session_secret))
    }
}

impl Default for WebPortalRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Request body for `POST /api/v1/web/sessions`.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWebSessionRequest {
    #[serde(alias = "short_id")]
    pub short_id: String,
    #[serde(default)]
    pub code: String,
    /// `"control"` | `"view"` | `"terminal"`.
    #[serde(default = "default_web_mode")]
    pub mode: String,
}

impl std::fmt::Debug for CreateWebSessionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateWebSessionRequest")
            .field("short_id", &self.short_id)
            .field("code", &"<redacted>")
            .field("mode", &self.mode)
            .finish()
    }
}

fn default_web_mode() -> String {
    "control".to_owned()
}

/// JSON reply returned when a Web session is created.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSessionCreatedReply {
    pub session_id: String,
    pub session_secret: String,
    pub device_name: String,
    pub short_id: String,
    pub width: u16,
    pub height: u16,
    pub codec: String,
    pub read_only: bool,
    pub is_share: bool,
    pub headless_terminal: bool,
    pub expires_unix_ms: Option<u64>,
}

/// `GET /` — serves the built-in zero-install WebCodecs remote-control SPA.
pub(crate) async fn index_html() -> Response {
    spa_html_response()
}

/// `GET /s/{share_token}` — serves the built-in SPA in guest share mode.
pub(crate) async fn share_html(Path(_share_token): Path<String>) -> Response {
    spa_html_response()
}

fn spa_html_response() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    (StatusCode::OK, headers, INDEX_HTML).into_response()
}

/// `POST /api/v1/web/sessions` — dials a registered online device by 9-digit ID + code.
pub(crate) async fn create_web_session(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let source = client_ip(&parts, peer.ip(), state.trust_proxy);
    let now_inst = Instant::now();
    if !state.lookup_limiter.check_and_record(source, now_inst) {
        return too_many_requests();
    }

    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let payload: CreateWebSessionRequest = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => return bad_request(),
    };

    let short_id: String = payload
        .short_id
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if short_id.len() != 9 || !short_id.bytes().all(|b| b.is_ascii_digit()) {
        return json_error(StatusCode::BAD_REQUEST, "请输入有效的 9 位数字设备 ID");
    }

    let mode = payload.mode.trim().to_ascii_lowercase();
    let (requested_perm, headless_terminal) = match mode.as_str() {
        "view" => (permission::VIEW, false),
        "control" => (permission::CONTROL, false),
        "terminal" => (permission::CONTROL, true),
        _ => return json_error(StatusCode::BAD_REQUEST, "未知的连接模式"),
    };

    let code_trimmed = payload.code.trim().to_owned();
    if code_trimmed.len() > 128 {
        return bad_request();
    }

    let Some(_connect_guard) = state.web_portal.try_begin_source_connect(source) else {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "同一来源同时建立网页远控会话过多，请稍后重试",
        );
    };
    let Some(wrong_code_attempt) = state.wrong_codes.try_begin(source, now_inst) else {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "验证码尝试次数过多，请稍后再试",
        );
    };

    let db = Arc::clone(&state.db);
    let lookup_id = short_id.clone();
    let now_ms = unix_ms();
    let row =
        match tokio::task::spawn_blocking(move || db.lookup(&lookup_id, now_ms, HEARTBEAT_WINDOW))
            .await
        {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => return json_error(StatusCode::NOT_FOUND, "未找到该设备 ID"),
            Ok(Err(_)) | Err(_) => return internal(),
        };
    if !row.online {
        return json_error(StatusCode::CONFLICT, "目标设备当前离线，无法建立连接");
    }
    let Some(addr_json) = row.addr_json else {
        return json_error(StatusCode::CONFLICT, "目标设备尚未上报在线连接地址");
    };
    let Ok(addr) = serde_json::from_str::<EndpointAddr>(&addr_json) else {
        return internal();
    };
    let Ok(expected_pk) = PublicKey::from_bytes(&row.public_key) else {
        return internal();
    };
    if addr.id != expected_pk {
        return json_error(StatusCode::CONFLICT, "设备公钥与在线地址不匹配");
    }

    match dial_and_register_web_session(
        &state,
        addr,
        expected_pk,
        short_id,
        row.name,
        if code_trimmed.is_empty() {
            None
        } else {
            Some(code_trimmed)
        },
        requested_perm,
        false,
        None,
        headless_terminal,
        None,
        None,
        Some(wrong_code_attempt),
    )
    .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(resp) => resp,
    }
}

/// Entry point called by `share_api::create_share_session` (`POST /api/v1/share/{token}/session`).
/// Strictly locks `permission::VIEW` and `is_share_guest = true`, reusing a
/// shared read-only `WebSession` per active `share_token` so multiple guests
/// can watch concurrently without hitting `Busy` on the controlled peer.
pub(crate) async fn start_share_guest_session(state: ApiState, share: ShareEntry) -> Response {
    let now_ms = unix_ms();
    if share.expires_unix_ms <= now_ms {
        return json_error(StatusCode::NOT_FOUND, "分享链接已到期");
    }

    let dial_lock = state.web_portal.share_dial_lock(&share.share_token);
    let _dial_guard = dial_lock.lock().await;

    // Fast path: reuse existing live read-only WebSession for this share_token.
    if let Some(existing) = state.web_portal.get_by_share_token(&share.share_token)
        && existing.expires_unix_ms.is_none_or(|exp| exp > unix_ms())
    {
        existing.touch();
        let Ok(guest_secret) = existing.add_guest_secret() else {
            return internal();
        };
        let (width, height) = {
            let m = existing.meta.lock().unwrap_or_else(PoisonError::into_inner);
            (m.width, m.height)
        };
        return Json(WebSessionCreatedReply {
            session_id: existing.session_id.clone(),
            session_secret: guest_secret,
            device_name: existing.device_name.clone(),
            short_id: existing.short_id.clone(),
            width,
            height,
            codec: existing.codec.clone(),
            read_only: true,
            is_share: true,
            headless_terminal: false,
            expires_unix_ms: existing.expires_unix_ms,
        })
        .into_response();
    }

    let db = Arc::clone(&state.db);
    let lookup_id = share.short_id.clone();
    let row =
        match tokio::task::spawn_blocking(move || db.lookup(&lookup_id, now_ms, HEARTBEAT_WINDOW))
            .await
        {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => return json_error(StatusCode::NOT_FOUND, "被分享的设备不存在"),
            Ok(Err(_)) | Err(_) => return internal(),
        };
    if !row.online {
        return json_error(StatusCode::CONFLICT, "被分享的设备当前不在线");
    }
    let Some(addr_json) = row.addr_json else {
        return json_error(StatusCode::CONFLICT, "被分享的设备未就绪");
    };
    let Ok(addr) = serde_json::from_str::<EndpointAddr>(&addr_json) else {
        return internal();
    };
    let Ok(expected_pk) = PublicKey::from_bytes(&share.owner_public_key) else {
        return internal();
    };
    if addr.id != expected_pk {
        return json_error(StatusCode::CONFLICT, "分享设备公钥校验不通过");
    }

    let revoke_rx = share.subscribe_revoke();
    match dial_and_register_web_session(
        &state,
        addr,
        expected_pk,
        share.short_id,
        share.device_name,
        Some(share.temp_code),
        permission::VIEW, // HARD-LOCKED read-only permission!
        true,
        Some(share.share_token),
        false,
        Some(share.expires_unix_ms),
        Some(revoke_rx),
        None,
    )
    .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(resp) => resp,
    }
}

#[allow(clippy::too_many_arguments)]
async fn dial_and_register_web_session(
    state: &ApiState,
    addr: EndpointAddr,
    expected_pk: PublicKey,
    short_id: String,
    device_name: String,
    code: Option<String>,
    requested_perm: u8,
    is_share_guest: bool,
    share_token: Option<String>,
    headless_terminal: bool,
    expires_unix_ms: Option<u64>,
    share_revoke_rx: Option<watch::Receiver<bool>>,
    wrong_code_attempt: Option<WrongCodeAttempt>,
) -> Result<WebSessionCreatedReply, Response> {
    let effective_perm = if is_share_guest {
        permission::VIEW
    } else {
        requested_perm
    };

    let permit = match Arc::clone(&state.web_portal.slots).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            state.web_portal.reap_idle_now().await;
            Arc::clone(&state.web_portal.slots)
                .try_acquire_owned()
                .map_err(|_| {
                    json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "服务器并发网页远控会话已达上限 (32)，请稍后重试",
                    )
                })?
        }
    };

    let relay_opt = match (&state.relay_url, state.relay_port) {
        (_, Some(port)) => RelayOpt::Custom(format!("http://127.0.0.1:{port}")),
        (Some(url), None) => RelayOpt::Custom(url.clone()),
        (None, None) => RelayOpt::Disabled,
    };
    let secret_key = iroh::SecretKey::generate();
    let relay_guard = Some(
        state
            .relay_admission
            .register_ephemeral(*secret_key.public().as_bytes()),
    );

    let node = build_endpoint(&EndpointConfig {
        relay: relay_opt,
        bind: None,
        accept: false,
        secret_key: Some(secret_key),
        ..EndpointConfig::default()
    })
    .await
    .map_err(|e| {
        json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("网关端点初始化失败：{e}"),
        )
    })?;

    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let pw = code.map(PasswordInput::new);
    let connect_res = connect_controller_addr_within(
        &node,
        &addr,
        caps,
        effective_perm,
        None,
        pw.as_ref(),
        || {},
        CONNECT_TIMEOUT,
        Duration::from_secs(20),
        WEB_GATEWAY_FEATURES,
    )
    .await;

    let controller = match connect_res {
        Ok(sess) => {
            if let Some(attempt) = wrong_code_attempt {
                attempt.succeed();
            }
            sess
        }
        Err(err) => {
            node.endpoint.close().await;
            if let Some(attempt) = wrong_code_attempt {
                if matches!(
                    err,
                    ConnectError::PasswordRequired
                        | ConnectError::Rejected(_)
                        | ConnectError::Handshake(_)
                ) {
                    attempt.fail();
                } else {
                    attempt.succeed();
                }
            }
            let (status, msg) = map_connect_error(&err);
            return Err(json_error(status, &msg));
        }
    };

    if controller.remote_id() != expected_pk {
        node.endpoint.close().await;
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "远端公钥与目录注册身份不一致，已拒绝连接",
        ));
    }

    let welcome = controller.welcome();
    let read_only = is_share_guest
        || effective_perm != permission::CONTROL
        || controller.permission() != permission::CONTROL;
    let controller = Arc::new(controller);

    let input = if read_only {
        None
    } else {
        controller.open_input().await.ok()
    };

    if headless_terminal && !read_only {
        let _ = controller
            .send_control(ControlMessage::SetVideoPaused { paused: true })
            .await;
    }

    let session_id = random_b64_token::<16>().map_err(|_| internal())?;
    let session_secret = random_b64_token::<32>().map_err(|_| internal())?;
    let (closed_tx, closed_rx) = watch::channel(false);

    let initial_displays: Vec<WebDisplayDto> = controller
        .last_display_list()
        .unwrap_or_default()
        .iter()
        .map(WebDisplayDto::from)
        .collect();

    let codec_name = match welcome.codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
        Codec::Yuv444 => "yuv444",
    }
    .to_owned();

    let web_session = Arc::new(WebSession {
        session_id: session_id.clone(),
        secret_hashes: Mutex::new(vec![hash_secret(&session_secret)]),
        share_token: share_token.clone(),
        codec: codec_name.clone(),
        read_only,
        is_share_guest,
        device_name: device_name.clone(),
        short_id: short_id.clone(),
        expires_unix_ms,
        node: Some(node),
        controller: Some(Arc::clone(&controller)),
        input,
        input_seq: AtomicU32::new(1),
        active_term_id: AtomicU32::new(0),
        next_term_id: AtomicU32::new(1),
        closed: AtomicBool::new(false),
        closed_tx,
        last_activity_ms: AtomicU64::new(unix_ms()),
        active_streams: AtomicUsize::new(0),
        meta: Mutex::new(SessionMetaState {
            width: welcome.width,
            height: welcome.height,
            quality_tier: "hd".to_owned(),
            displays: initial_displays,
        }),
        latest_cursor: Mutex::new("default".to_owned()),
        latest_keyframe: Mutex::new(None),
        terminal_backlog: Mutex::new(String::new()),
        subscribers: Mutex::new(Vec::new()),
        _permit: permit,
        _relay_guard: relay_guard,
    });

    state
        .web_portal
        .sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(session_id.clone(), Arc::clone(&web_session));
    if let Some(token) = share_token {
        state
            .web_portal
            .share_sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token, session_id.clone());
    }

    spawn_session_pump(
        Arc::clone(&state.web_portal),
        Arc::clone(&web_session),
        controller,
        closed_rx.clone(),
    );
    spawn_lifecycle_watcher(
        Arc::clone(&state.web_portal),
        Arc::clone(&web_session),
        closed_rx,
        share_revoke_rx,
        state.web_portal.idle_timeout,
    );

    if headless_terminal && !read_only {
        let _ = open_session_terminal(&web_session, 120, 32).await;
    }

    Ok(WebSessionCreatedReply {
        session_id,
        session_secret,
        device_name,
        short_id,
        width: welcome.width,
        height: welcome.height,
        codec: codec_name,
        read_only,
        is_share: is_share_guest,
        headless_terminal: headless_terminal && !read_only,
        expires_unix_ms,
    })
}

fn spawn_session_pump(
    registry: Arc<WebPortalRegistry>,
    session: Arc<WebSession>,
    controller: Arc<ControllerSession>,
    mut closed_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut ctrl_rx = controller.subscribe_control();
        let mut ctrl_open = true;
        let mut report_tick = tokio::time::interval(Duration::from_millis(250));
        let mut received_frames = 0u64;
        let mut completed_bytes = 0u64;
        let mut last_seq = 0u64;
        let mut last_kf_seq = 0u64;
        let mut needs_keyframe = false;
        let mut last_kf_req_at: Option<Instant> = None;

        loop {
            if *closed_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = closed_rx.changed() => break,
                _ = controller.wait_closed() => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("远端被控设备已断开连接").await;
                    break;
                }
                _ = report_tick.tick() => {
                    let _ = controller.send_control(ControlMessage::ReceiverReport(ReceiverReport {
                        received: received_frames,
                        decoded: received_frames,
                        dropped_stale: 0,
                        late: 0,
                        last_decoded_seq: last_seq,
                    })).await;
                    let _ = controller.send_control(ControlMessage::StreamReport(StreamReport {
                        completed_bytes,
                        late_holed: 0,
                        late_starved: 0,
                        last_keyframe_seq: last_kf_seq,
                        fec_recovered: 0,
                        parity_bytes: 0,
                    })).await;
                    if needs_keyframe && last_kf_req_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                        last_kf_req_at = Some(Instant::now());
                        let _ = controller.send_control(ControlMessage::KeyframeRequest { after_seq: last_seq }).await;
                    }
                    if let Some(rtt_ms) = controller.connection_info().rtt_ms {
                        let stats = serde_json::json!({
                            "type": "stats",
                            "rttMs": (rtt_ms.round() as u32),
                        }).to_string();
                        session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, 0, stats.as_bytes()), false);
                    }
                }
                ctrl_msg = ctrl_rx.recv(), if ctrl_open => {
                    match ctrl_msg {
                        Ok(msg) => handle_incoming_control(&session, msg),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => ctrl_open = false,
                    }
                }
                frame_res = controller.next_frame_stream() => {
                    let Some(stream) = frame_res.ok().flatten() else {
                        let _ = registry.remove(&session.session_id);
                        session.shutdown_transport("视频传输连接已结束").await;
                        break;
                    };
                    let header = stream.header.clone();
                    let budget = if header.is_keyframe() {
                        Duration::from_secs(2)
                    } else {
                        Duration::from_millis(120)
                    };
                    match stream.read_payload(Instant::now() + budget).await {
                        Ok(data) => {
                            received_frames += 1;
                            completed_bytes += data.len() as u64;
                            last_seq = header.seq;
                            let is_kf = header.is_keyframe();
                            let ts_ms = (header.capture_ns / 1_000_000) as u32;
                            if header.width > 0 && header.height > 0 {
                                let mut meta = session.meta.lock().unwrap_or_else(PoisonError::into_inner);
                                if meta.width != header.width || meta.height != header.height {
                                    meta.width = header.width;
                                    meta.height = header.height;
                                    drop(meta);
                                    let res_json = serde_json::json!({
                                        "type": "resolution",
                                        "displayId": header.display_id,
                                        "width": header.width,
                                        "height": header.height,
                                    }).to_string();
                                    session.broadcast_frame(pack_stream_frame(FRAME_KIND_META, 0, ts_ms, res_json.as_bytes()), false);
                                }
                            }
                            let flags = if is_kf { 1u8 } else { 0u8 };
                            let chunk = pack_stream_frame(FRAME_KIND_VIDEO, flags, ts_ms, &data);
                            if is_kf {
                                last_kf_seq = header.seq;
                                needs_keyframe = false;
                                *session.latest_keyframe.lock().unwrap_or_else(PoisonError::into_inner) =
                                    Some(chunk.clone());
                            } else if needs_keyframe {
                                continue;
                            }
                            if session.broadcast_frame(chunk, !is_kf) {
                                needs_keyframe = true;
                            }
                        }
                        Err(_) => {
                            needs_keyframe = true;
                        }
                    }
                }
            }
        }
    });
}

fn handle_incoming_control(session: &WebSession, msg: ControlMessage) {
    match msg {
        ControlMessage::CursorState { shape, locked } => {
            let css = if locked {
                "none"
            } else {
                cursor_shape_to_css(shape)
            };
            *session
                .latest_cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = css.to_owned();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_CURSOR, 0, 0, css.as_bytes()),
                false,
            );
        }
        ControlMessage::DisplayList { displays } => {
            let dtos: Vec<WebDisplayDto> = displays.iter().map(WebDisplayDto::from).collect();
            session
                .meta
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .displays = dtos.clone();
            let payload = serde_json::json!({
                "type": "displays",
                "displays": dtos,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::DisplaySwitched {
            display_id,
            width,
            height,
        } => {
            {
                let mut m = session.meta.lock().unwrap_or_else(PoisonError::into_inner);
                m.width = width;
                m.height = height;
            }
            *session
                .latest_keyframe
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            let payload = serde_json::json!({
                "type": "resolution",
                "displayId": display_id,
                "width": width,
                "height": height,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::QualityTierApplied {
            tier,
            target_bitrate_kbps,
        } => {
            session
                .meta
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .quality_tier = tier.as_str().to_owned();
            let payload = serde_json::json!({
                "type": "quality",
                "tier": tier.as_str(),
                "bitrateKbps": target_bitrate_kbps,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_META, 0, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::TerminalOpened { term_id, shell } => {
            if session.active_term_id.load(Ordering::Acquire) == term_id {
                let payload = serde_json::json!({
                    "event": "opened",
                    "termId": term_id,
                    "shell": shell,
                })
                .to_string();
                session.broadcast_frame(
                    pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                    false,
                );
            }
        }
        ControlMessage::TerminalRefused { term_id, reason } => {
            let _ = session.active_term_id.compare_exchange(
                term_id,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            let payload = serde_json::json!({
                "event": "refused",
                "termId": term_id,
                "reason": reason,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                false,
            );
        }
        ControlMessage::TerminalData { term_id, data } => {
            if session.active_term_id.load(Ordering::Acquire) == term_id && !data.is_empty() {
                let text = String::from_utf8_lossy(&data);
                {
                    let mut backlog = session
                        .terminal_backlog
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    backlog.push_str(&text);
                    if backlog.len() > TERMINAL_BACKLOG_MAX {
                        let mut cut = backlog.len() - TERMINAL_BACKLOG_MAX;
                        while cut < backlog.len() && !backlog.is_char_boundary(cut) {
                            cut += 1;
                        }
                        backlog.drain(..cut);
                    }
                }
                session.broadcast_frame(
                    pack_stream_frame(FRAME_KIND_TERMINAL, 0, 0, text.as_bytes()),
                    false,
                );
            }
        }
        ControlMessage::TerminalExited { term_id, exit_code } => {
            let _ = session.active_term_id.compare_exchange(
                term_id,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            let payload = serde_json::json!({
                "event": "exited",
                "termId": term_id,
                "exitCode": exit_code,
            })
            .to_string();
            session.broadcast_frame(
                pack_stream_frame(FRAME_KIND_TERMINAL, 1, 0, payload.as_bytes()),
                false,
            );
        }
        _ => {}
    }
}

fn spawn_lifecycle_watcher(
    registry: Arc<WebPortalRegistry>,
    session: Arc<WebSession>,
    mut closed_rx: watch::Receiver<bool>,
    mut share_revoke_rx: Option<watch::Receiver<bool>>,
    idle_timeout: Duration,
) {
    let hard_deadline = session.expires_unix_ms.map(|exp| {
        let now = unix_ms();
        tokio::time::Instant::now() + Duration::from_millis(exp.saturating_sub(now))
    });

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        loop {
            if *closed_rx.borrow() {
                break;
            }
            if share_revoke_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                let _ = registry.remove(&session.session_id);
                session.shutdown_transport("主持人已撤回该分享链接").await;
                break;
            }
            tokio::select! {
                _ = closed_rx.changed() => break,
                () = async {
                    match &mut share_revoke_rx {
                        Some(rx) => {
                            while rx.changed().await.is_ok() {
                                if *rx.borrow() {
                                    return;
                                }
                            }
                            std::future::pending::<()>().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("主持人已撤回该分享链接").await;
                    break;
                }
                () = async {
                    match hard_deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let _ = registry.remove(&session.session_id);
                    session.shutdown_transport("15 分钟限时分享已到期").await;
                    break;
                }
                _ = ticker.tick() => {
                    let now = unix_ms();
                    if session.is_idle_expired(now, idle_timeout) {
                        let _ = registry.remove(&session.session_id);
                        session.shutdown_transport("会话超过 45 秒无活跃连接，已自动回收").await;
                        break;
                    }
                    if session.active_streams.load(Ordering::Acquire) > 0 {
                        session.broadcast_frame(pack_stream_frame(FRAME_KIND_PING, 0, 0, &[]), false);
                    }
                }
            }
        }
    });
}

struct WebChunkStream {
    rx: mpsc::Receiver<Bytes>,
    session: Arc<WebSession>,
}

impl WebChunkStream {
    /// Creates a stream whose `active_streams` slot was ALREADY atomically
    /// reserved via [`WebSession::try_acquire_stream_slot`].
    fn from_acquired(session: Arc<WebSession>, rx: mpsc::Receiver<Bytes>) -> Self {
        session.touch();
        Self { rx, session }
    }
}

impl Stream for WebChunkStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => {
                self.session.touch();
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for WebChunkStream {
    fn drop(&mut self) {
        self.session.active_streams.fetch_sub(1, Ordering::AcqRel);
        self.session.touch();
    }
}

/// `GET /api/v1/web/sessions/{sid}/stream` — binary chunked media & telemetry stream.
pub(crate) async fn stream_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    if session.closed.load(Ordering::Acquire) {
        return not_found();
    }
    if !session.try_acquire_stream_slot() {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "当前会话并发观看流数量已达上限",
        );
    }
    let rx = session.subscribe_stream();
    let stream = WebChunkStream::from_acquired(Arc::clone(&session), rx);
    if let Some(ctrl) = &session.controller {
        let _ = ctrl
            .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
            .await;
    }
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp_headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebAction {
    MouseMove {
        nx: f32,
        ny: f32,
    },
    MouseButton {
        button: u8,
        down: bool,
        nx: f32,
        ny: f32,
    },
    Wheel {
        dx: i32,
        dy: i32,
        nx: f32,
        ny: f32,
    },
    Key {
        scancode: u16,
        #[serde(default)]
        extended: bool,
        down: bool,
    },
    ReleaseAll,
    Text {
        text: String,
    },
    Shortcut {
        combo: String,
    },
    Quality {
        tier: String,
    },
    SelectDisplay {
        #[serde(alias = "displayId")]
        display_id: u8,
    },
    Keyframe,
    SetVideoPaused {
        paused: bool,
    },
    TerminalOpen {
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    TerminalInput {
        data: String,
    },
    TerminalResize {
        cols: u16,
        rows: u16,
    },
    TerminalClose,
}

fn default_cols() -> u16 {
    120
}

fn default_rows() -> u16 {
    32
}

/// `POST /api/v1/web/sessions/{sid}/action` — dispatches mouse/keyboard/terminal/display
/// commands; **strictly returns `403 Forbidden` for read-only / share guest sessions**.
pub(crate) async fn web_session_action(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    session.touch();

    // Hard security isolation: guest share sessions and view-only sessions are
    // strictly forbidden from sending ANY input, terminal, or control action!
    if session.is_share_guest || session.read_only {
        return json_error(
            StatusCode::FORBIDDEN,
            "仅观看会话禁止发送任何键鼠控制或终端指令",
        );
    }

    let (_, body) = req.into_parts();
    let bytes = match read_body(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let action: WebAction = match serde_json::from_slice(&bytes) {
        Ok(a) => a,
        Err(_) => return bad_request(),
    };

    if let Err(resp) = execute_web_action(&session, action).await {
        return resp;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/web/sessions/{sid}/ping` — lightweight keepalive for active tabs.
pub(crate) async fn ping_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return not_found();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    session.touch();
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/web/sessions/{sid}/close` — explicitly closes a Web session.
/// For shared guest sessions with other active viewers, only revokes the
/// caller's guest bearer token so other visitors keep watching uninterrupted.
pub(crate) async fn close_web_session(
    State(state): State<ApiState>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = state.web_portal.get(sid.trim()) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    if !session.verify_bearer(&headers) {
        return unauthorized();
    }
    if session.is_share_guest {
        let remaining_tokens = session.revoke_bearer_hash(&headers);
        if remaining_tokens > 0 || session.active_streams.load(Ordering::Acquire) > 0 {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
    let _ = state.web_portal.remove(sid.trim());
    session
        .shutdown_transport("用户已主动结束网页远控会话")
        .await;
    StatusCode::NO_CONTENT.into_response()
}

async fn open_session_terminal(session: &WebSession, cols: u16, rows: u16) -> Result<(), Response> {
    let Some(ctrl) = &session.controller else {
        return Ok(());
    };
    let prev = session.active_term_id.swap(0, Ordering::AcqRel);
    if prev != 0 {
        let _ = ctrl
            .send_control(ControlMessage::TerminalClose { term_id: prev })
            .await;
    }
    session
        .terminal_backlog
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    let term_id = session.next_term_id.fetch_add(1, Ordering::Relaxed).max(1);
    session.active_term_id.store(term_id, Ordering::Release);
    ctrl.send_control(ControlMessage::TerminalOpen {
        term_id,
        cols: cols.clamp(20, 400),
        rows: rows.clamp(5, 200),
    })
    .await
    .map_err(|_| json_error(StatusCode::GONE, "远控会话已关闭"))
}

async fn execute_web_action(session: &WebSession, action: WebAction) -> Result<(), Response> {
    let send_input = |kind: InputKind| {
        if let Some(input) = &session.input {
            let seq = session.input_seq.fetch_add(1, Ordering::Relaxed);
            let _ = input.send(InputEvent {
                seq,
                t_ns: monotonic_ns(),
                kind,
            });
        }
    };

    match action {
        WebAction::MouseMove { nx, ny } => {
            send_input(InputKind::MouseMove {
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::MouseButton {
            button,
            down,
            nx,
            ny,
        } => {
            let Some(btn) = map_button(button) else {
                return Err(bad_request());
            };
            send_input(InputKind::MouseButton {
                button: btn,
                down,
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::Wheel { dx, dy, nx, ny } => {
            send_input(InputKind::Wheel {
                dx: dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                dy: dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                x: norm_u16(nx),
                y: norm_u16(ny),
            });
        }
        WebAction::Key {
            scancode,
            extended,
            down,
        } => {
            send_input(if down {
                InputKind::KeyDown {
                    scan: scancode,
                    extended,
                }
            } else {
                InputKind::KeyUp {
                    scan: scancode,
                    extended,
                }
            });
        }
        WebAction::ReleaseAll => {
            send_input(InputKind::ReleaseAll);
        }
        WebAction::Text { text } => {
            let cleaned: String = text.chars().filter(|&c| c != '\0').collect();
            let mut start = 0usize;
            while start < cleaned.len() {
                let mut end = (start + TEXT_CHUNK_MAX).min(cleaned.len());
                while end > start && !cleaned.is_char_boundary(end) {
                    end -= 1;
                }
                if end == start {
                    break;
                }
                send_input(InputKind::Text(cleaned[start..end].to_owned()));
                start = end;
            }
        }
        WebAction::Shortcut { combo } => {
            let Some(keys) = shortcut_scancodes(combo.trim()) else {
                return Err(bad_request());
            };
            for &(scan, extended) in keys {
                send_input(InputKind::KeyDown { scan, extended });
            }
            for &(scan, extended) in keys.iter().rev() {
                send_input(InputKind::KeyUp { scan, extended });
            }
        }
        WebAction::Quality { tier } => {
            let Some(parsed) = QualityTier::from_name(tier.trim()) else {
                return Err(bad_request());
            };
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SetQualityTier { tier: parsed })
                    .await;
            }
        }
        WebAction::SelectDisplay { display_id } => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SelectDisplay { display_id })
                    .await;
            }
        }
        WebAction::Keyframe => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
                    .await;
            }
        }
        WebAction::SetVideoPaused { paused } => {
            if let Some(ctrl) = &session.controller {
                let _ = ctrl
                    .send_control(ControlMessage::SetVideoPaused { paused })
                    .await;
            }
        }
        WebAction::TerminalOpen { cols, rows } => {
            open_session_terminal(session, cols, rows).await?;
        }
        WebAction::TerminalInput { data } => {
            if data.len() > TERM_INPUT_MAX {
                return Err(bad_request());
            }
            let term_id = session.active_term_id.load(Ordering::Acquire);
            if term_id != 0
                && !data.is_empty()
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalData {
                        term_id,
                        data: data.into_bytes(),
                    })
                    .await;
            }
        }
        WebAction::TerminalResize { cols, rows } => {
            let term_id = session.active_term_id.load(Ordering::Acquire);
            if term_id != 0
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalResize {
                        term_id,
                        cols: cols.clamp(20, 400),
                        rows: rows.clamp(5, 200),
                    })
                    .await;
            }
        }
        WebAction::TerminalClose => {
            let term_id = session.active_term_id.swap(0, Ordering::AcqRel);
            if term_id != 0
                && let Some(ctrl) = &session.controller
            {
                let _ = ctrl
                    .send_control(ControlMessage::TerminalClose { term_id })
                    .await;
            }
        }
    }
    Ok(())
}

fn norm_u16(v: f32) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

fn map_button(button: u8) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Right),
        3 => Some(MouseButton::Middle),
        4 => Some(MouseButton::X1),
        5 => Some(MouseButton::X2),
        _ => None,
    }
}

fn shortcut_scancodes(combo: &str) -> Option<&'static [(u16, bool)]> {
    match combo {
        "ctrl_alt_del" => Some(&[(0x1D, false), (0x38, false), (0x53, true)]),
        "win_d" => Some(&[(0x5B, true), (0x20, false)]),
        "win_l" => Some(&[(0x5B, true), (0x26, false)]),
        "alt_tab" => Some(&[(0x38, false), (0x0F, false)]),
        "alt_f4" => Some(&[(0x38, false), (0x3E, false)]),
        "task_mgr" => Some(&[(0x1D, false), (0x2A, false), (0x01, false)]),
        _ => None,
    }
}

fn cursor_shape_to_css(shape: CursorShape) -> &'static str {
    match shape {
        CursorShape::Default => "default",
        CursorShape::Text => "text",
        CursorShape::Pointer => "pointer",
        CursorShape::Wait => "wait",
        CursorShape::Progress => "progress",
        CursorShape::Crosshair => "crosshair",
        CursorShape::ResizeNwSe => "nwse-resize",
        CursorShape::ResizeNeSw => "nesw-resize",
        CursorShape::ResizeEw => "ew-resize",
        CursorShape::ResizeNs => "ns-resize",
        CursorShape::Move => "move",
        CursorShape::NotAllowed => "not-allowed",
        CursorShape::Help => "help",
        CursorShape::Hidden => "none",
    }
}

fn map_connect_error(err: &ConnectError) -> (StatusCode, String) {
    match err {
        ConnectError::PasswordRequired => (
            StatusCode::UNAUTHORIZED,
            "目标设备需要输入连接验证码".into(),
        ),
        ConnectError::Rejected(_) => (
            StatusCode::UNAUTHORIZED,
            "验证码错误或被控端拒绝了连接".into(),
        ),
        ConnectError::Busy => (
            StatusCode::CONFLICT,
            "目标设备当前正处于另一场远控会话中".into(),
        ),
        ConnectError::Timeout | ConnectError::AuthorizeTimeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "连接目标设备超时，请检查网络或等待对方确认".into(),
        ),
        other => (
            StatusCode::BAD_GATEWAY,
            format!("无法建立 QUIC 远控会话：{other}"),
        ),
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}
