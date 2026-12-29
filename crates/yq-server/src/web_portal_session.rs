//! Session registry, bearer token verification, and binary chunk stream
//! primitives for the built-in WebCodecs remote-control portal.

use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::http::{HeaderMap, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::{BufMut, Bytes, BytesMut};
use futures_core::Stream;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use yq_core::protocol::{ControlMessage, DisplayEntry};
use yq_core::transport::controller::{ControllerSession, InputSender};
use yq_core::transport::endpoint::NodeEndpoint;

use crate::api::unix_ms;
use crate::auth::RateLimitKey;
use crate::relay::EphemeralRelayKeyGuard;
use crate::web_portal::spawn_lifecycle_watcher;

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
/// Binary stream chunk kind: PCM s16le stereo audio frame (48 kHz).
pub const FRAME_KIND_AUDIO: u8 = 0x06;
/// Binary stream chunk kind: UTF-8 remote clipboard text sync event.
pub const FRAME_KIND_CLIPBOARD: u8 = 0x07;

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

pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub(crate) fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.trim().split_once(' ')?;
    if scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty() && token.len() <= 256 {
        Some(token.trim())
    } else {
        None
    }
}

pub(crate) fn random_b64_token<const N: usize>() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebDisplayDto {
    pub id: u8,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub primary: bool,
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
pub(crate) struct SessionMetaState {
    pub width: u16,
    pub height: u16,
    pub quality_tier: String,
    pub displays: Vec<WebDisplayDto>,
}

/// Live server-managed Web remote session.
pub struct WebSession {
    pub session_id: String,
    pub(crate) secret_hashes: Mutex<Vec<[u8; 32]>>,
    pub(crate) share_token: Option<String>,
    pub codec: String,
    pub read_only: bool,
    pub is_share_guest: bool,
    pub device_name: String,
    pub short_id: String,
    pub expires_unix_ms: Option<u64>,
    pub(crate) node: Option<NodeEndpoint>,
    pub(crate) controller: Option<Arc<ControllerSession>>,
    pub(crate) input: Option<InputSender>,
    pub(crate) input_seq: AtomicU32,
    pub(crate) active_term_id: AtomicU32,
    pub(crate) next_term_id: AtomicU32,
    pub(crate) closed: AtomicBool,
    pub(crate) audio_enabled: AtomicBool,
    pub(crate) webrtc_supported: AtomicBool,
    pub(crate) closed_tx: watch::Sender<bool>,
    pub(crate) last_activity_ms: AtomicU64,
    pub(crate) active_streams: AtomicUsize,
    pub(crate) meta: Mutex<SessionMetaState>,
    pub(crate) latest_cursor: Mutex<String>,
    pub(crate) latest_keyframe: Mutex<Option<Bytes>>,
    pub(crate) terminal_backlog: Mutex<String>,
    pub(crate) subscribers: Mutex<Vec<mpsc::Sender<Bytes>>>,
    pub(crate) _permit: OwnedSemaphorePermit,
    pub(crate) _relay_guard: Option<EphemeralRelayKeyGuard>,
}

impl WebSession {
    pub(crate) fn verify_bearer(&self, headers: &HeaderMap) -> bool {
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

    pub(crate) fn revoke_bearer_hash(&self, headers: &HeaderMap) -> usize {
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

    pub(crate) fn add_guest_secret(&self) -> Result<String, getrandom::Error> {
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

    pub(crate) fn max_streams(&self) -> usize {
        if self.is_share_guest {
            MAX_STREAMS_PER_SHARE_SESSION
        } else {
            MAX_STREAMS_PER_SESSION
        }
    }

    pub(crate) fn try_acquire_stream_slot(&self) -> bool {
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

    pub(crate) fn touch(&self) {
        self.last_activity_ms.store(unix_ms(), Ordering::Relaxed);
    }

    pub(crate) fn is_idle_expired(&self, now_ms: u64, idle_timeout: Duration) -> bool {
        if self.active_streams.load(Ordering::Acquire) > 0 {
            return false;
        }
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        now_ms.saturating_sub(last) >= idle_timeout.as_millis() as u64
    }

    pub(crate) fn broadcast_frame(&self, frame: Bytes, is_video_delta: bool) -> bool {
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

    pub(crate) fn subscribe_stream(&self) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE_CAP);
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
                "audioEnabled": self.audio_enabled.load(Ordering::Acquire),
                "webrtcSupported": self.webrtc_supported.load(Ordering::Acquire),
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
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            return rx;
        }
        subs.push(tx);
        rx
    }

    pub(crate) async fn shutdown_transport(&self, reason: &str) {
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
            if self.closed.swap(true, Ordering::AcqRel) {
                return;
            }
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
pub(crate) struct SourceConnectGuard {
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
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) idle_timeout: Duration,
    pub(crate) sessions: Mutex<HashMap<String, Arc<WebSession>>>,
    pub(crate) share_sessions: Mutex<HashMap<String, String>>,
    pub(crate) share_dial_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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

    pub(crate) fn try_begin_source_connect(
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

    pub(crate) fn share_dial_lock(&self, share_token: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .share_dial_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(share_token.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    pub(crate) fn get_by_share_token(&self, share_token: &str) -> Option<Arc<WebSession>> {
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

    pub(crate) fn get(&self, sid: &str) -> Option<Arc<WebSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(sid)
            .cloned()
    }

    pub(crate) fn remove(&self, sid: &str) -> Option<Arc<WebSession>> {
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

    pub(crate) async fn shutdown_all(&self, reason: &str) {
        let all: Vec<Arc<WebSession>> = {
            let ids: Vec<String> = self
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keys()
                .cloned()
                .collect();
            ids.into_iter().filter_map(|id| self.remove(&id)).collect()
        };
        for s in all {
            s.shutdown_transport(reason).await;
        }
    }

    pub(crate) async fn reap_idle_now(&self) {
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
            audio_enabled: AtomicBool::new(false),
            webrtc_supported: AtomicBool::new(false),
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

pub(crate) struct WebChunkStream {
    rx: mpsc::Receiver<Bytes>,
    session: Arc<WebSession>,
}

impl WebChunkStream {
    /// Creates a stream whose `active_streams` slot was ALREADY atomically
    /// reserved via [`WebSession::try_acquire_stream_slot`].
    pub(crate) fn from_acquired(session: Arc<WebSession>, rx: mpsc::Receiver<Bytes>) -> Self {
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
